use gpui::{
    Modifiers, ScrollDelta, ScrollEvent, TestAppContext, VisualTestContext as Vcx, point, px,
};
use wings_ui::Theme;

use super::{LAST_FADE, LAST_RING, LAST_ROW_REVEAL, bottom_fade_height, scroll_delta_for_bounds};
use crate::agents::agent_card::tests::{agents_state, center, open, press};
use crate::model::{BranchClusterModel, ChatRowModel, SidebarAction, SidebarState};

fn make_chat(prefix: &str, at: usize, pinned: bool) -> ChatRowModel {
    ChatRowModel {
        id: format!("{prefix}{at}"),
        title: format!("Chat {at}"),
        relative_time: "5m".into(),
        pinned,
        ..ChatRowModel::default()
    }
}

fn chats_state(count: usize) -> SidebarState {
    let mut state = agents_state();
    state.agents[0].selected = true;
    state.fleet_groups.clear();
    state.clusters = (0..count)
        .map(|at| BranchClusterModel::leaf(make_chat("c", at, false)))
        .collect();
    state.chat_list.extra.insert("alpha".into(), 10_000);
    state
}

fn pinned_state(count: usize) -> SidebarState {
    let mut state = agents_state();
    state.agents[0].selected = true;
    state.fleet_groups.clear();
    state.pinned = (0..count).map(|at| make_chat("p", at, true)).collect();
    state
}

fn sel(prefix: &str, at: usize) -> &'static str {
    format!("sidebar-chat-row-{prefix}{at}").leak()
}

fn step_focus(
    window: gpui::WindowHandle<crate::agents::agent_card::tests::Host>,
    vcx: &mut Vcx,
    back: bool,
) {
    window
        .update(vcx, |host, window, cx| {
            host.state.apply(SidebarAction::DismissContextMenu);
            if back {
                window.focus_prev(cx);
            } else {
                window.focus_next(cx);
            }
        })
        .unwrap();
    vcx.run_until_parked();
}

#[test]
fn scroll_delta_moves_minimally_without_jumping() {
    assert_eq!(scroll_delta_for_bounds(100.0, 400.0, 150.0, 190.0), 0.0);
    assert_eq!(scroll_delta_for_bounds(100.0, 400.0, 100.0, 400.0), 0.0);
    assert_eq!(scroll_delta_for_bounds(100.0, 400.0, 380.0, 420.0), -20.0);
    assert_eq!(scroll_delta_for_bounds(100.0, 400.0, 80.0, 120.0), 20.0);
    // Row taller than the viewport aligns its top edge.
    assert_eq!(scroll_delta_for_bounds(100.0, 200.0, 250.0, 500.0), -150.0);
}

#[gpui::test]
fn tab_and_shift_tab_scroll_short_list_both_ways_without_jump(cx: &mut TestAppContext) {
    const COUNT: usize = 30;
    let (window, mut vcx, seen) = open(cx, chats_state(COUNT), Theme::dark());
    let vp = vcx.debug_bounds("sidebar-sections-scroll").unwrap();
    let first = center(&mut vcx, "sidebar-chat-row-c0");
    vcx.simulate_click(first, Modifiers::none());
    vcx.run_until_parked();
    let c1_start = vcx.debug_bounds("sidebar-chat-row-c1").unwrap().top();
    let c25_start = vcx.debug_bounds("sidebar-chat-row-c25").unwrap().bottom();
    assert!(c25_start > vp.bottom(), "c25 should start below viewport");

    let mut reached_bottom = false;
    for _ in 0..COUNT * 3 {
        step_focus(window, &mut vcx, false);
        let _ = seen.take();
        press(&mut vcx, "enter");
        for action in seen.take() {
            if let SidebarAction::SelectSession(id) = action {
                let b = vcx
                    .debug_bounds(sel("c", id[1..].parse().unwrap()))
                    .unwrap();
                assert!(
                    b.top() >= vp.top() - px(1.0) && b.bottom() <= vp.bottom() + px(1.0),
                    "{id} out of viewport: {b:?} vs {vp:?}"
                );
                if id == "c1" {
                    assert_eq!(b.top(), c1_start, "visible row must not shift the list");
                }
                if id == "c25" {
                    assert!(
                        (vp.bottom() - b.bottom()).abs() <= px(2.0),
                        "should align to bottom edge without overshooting: {b:?} vs {vp:?}"
                    );
                    reached_bottom = true;
                }
            }
        }
        if reached_bottom {
            break;
        }
    }
    assert!(reached_bottom, "never tabbed to c25");

    let mut reached_top = false;
    for _ in 0..COUNT * 3 {
        step_focus(window, &mut vcx, true);
        let _ = seen.take();
        press(&mut vcx, "enter");
        for action in seen.take() {
            if let SidebarAction::SelectSession(id) = action {
                let b = vcx
                    .debug_bounds(sel("c", id[1..].parse().unwrap()))
                    .unwrap();
                assert!(
                    b.top() >= vp.top() - px(1.0) && b.bottom() <= vp.bottom() + px(1.0),
                    "{id} out of viewport on Shift+Tab: {b:?} vs {vp:?}"
                );
                if id == "c0" {
                    reached_top = true;
                }
            }
        }
        if reached_top {
            break;
        }
    }
    assert!(reached_top, "never shift-tabbed back to c0");
}

#[gpui::test]
fn tab_and_shift_tab_scroll_windowed_list_and_preserve_wheel_scroll(cx: &mut TestAppContext) {
    const COUNT: usize = 200;
    let (window, mut vcx, seen) = open(cx, chats_state(COUNT), Theme::dark());
    let vp = vcx.debug_bounds("sidebar-sections-scroll").unwrap();
    let first = center(&mut vcx, "sidebar-chat-row-c0");
    vcx.simulate_click(first, Modifiers::none());
    vcx.run_until_parked();

    // Tab forward past the bottom into a windowed list.
    let mut hit_c30 = false;
    for _ in 0..100 {
        step_focus(window, &mut vcx, false);
        let _ = seen.take();
        press(&mut vcx, "enter");
        for action in seen.take() {
            if let SidebarAction::SelectSession(id) = action
                && id == "c30"
            {
                let b = vcx.debug_bounds("sidebar-chat-row-c30").unwrap();
                assert!(
                    b.top() >= vp.top() - px(1.0) && b.bottom() <= vp.bottom() + px(1.0),
                    "c30 must scroll into view: {b:?} vs {vp:?}"
                );
                hit_c30 = true;
            }
        }
        if hit_c30 {
            break;
        }
    }
    assert!(hit_c30, "never reached c30 in windowed list");

    // Manual wheel scroll away must NOT snap back while focus stays on c30.
    vcx.simulate_event(ScrollEvent {
        position: point(px(100.0), px(500.0)),
        delta: ScrollDelta::Pixels(point(px(0.0), px(-4000.0))),
        ..ScrollEvent::default()
    });
    vcx.run_until_parked();
    let c30_after_wheel = vcx.debug_bounds("sidebar-chat-row-c30").unwrap();
    assert!(
        c30_after_wheel.bottom() < vp.top(),
        "wheel scroll away should keep c30 off-screen: {c30_after_wheel:?}"
    );

    // Shift+Tab to c29 scrolls it cleanly back into view.
    let mut hit_c29 = false;
    for _ in 0..5 {
        step_focus(window, &mut vcx, true);
        let _ = seen.take();
        press(&mut vcx, "enter");
        if seen
            .take()
            .contains(&SidebarAction::SelectSession("c29".into()))
        {
            let b = vcx.debug_bounds("sidebar-chat-row-c29").unwrap();
            assert!(
                b.top() >= vp.top() - px(1.0) && b.bottom() <= vp.bottom() + px(1.0),
                "c29 must scroll back into view: {b:?} vs {vp:?}"
            );
            hit_c29 = true;
            break;
        }
    }
    assert!(hit_c29, "never moved back to c29");
}

#[gpui::test]
fn tab_inside_overflowing_pinned_list_scrolls_pinned_viewport(cx: &mut TestAppContext) {
    let (window, mut vcx, seen) = open(cx, pinned_state(30), Theme::dark());
    let pvp = vcx.debug_bounds("sidebar-pinned-scroll").unwrap();
    assert!(
        vcx.debug_bounds("sidebar-chat-row-p20").unwrap().bottom() > pvp.bottom(),
        "p20 should start below pinned viewport"
    );
    let first = center(&mut vcx, "sidebar-chat-row-p0");
    vcx.simulate_click(first, Modifiers::none());
    vcx.run_until_parked();

    let mut hit_p20 = false;
    for _ in 0..80 {
        step_focus(window, &mut vcx, false);
        let _ = seen.take();
        press(&mut vcx, "enter");
        if seen
            .take()
            .contains(&SidebarAction::SelectSession("p20".into()))
        {
            let b = vcx.debug_bounds("sidebar-chat-row-p20").unwrap();
            assert!(
                b.top() >= pvp.top() - px(1.0) && b.bottom() <= pvp.bottom() + px(1.0),
                "p20 must be inside pinned viewport: {b:?} vs {pvp:?}"
            );
            hit_p20 = true;
            break;
        }
    }
    assert!(hit_p20, "never reached p20");

    let mut hit_p0 = false;
    for _ in 0..80 {
        step_focus(window, &mut vcx, true);
        let _ = seen.take();
        press(&mut vcx, "enter");
        if seen
            .take()
            .contains(&SidebarAction::SelectSession("p0".into()))
        {
            let b = vcx.debug_bounds("sidebar-chat-row-p0").unwrap();
            assert!(
                b.top() >= pvp.top() - px(1.0) && b.bottom() <= pvp.bottom() + px(1.0),
                "p0 must scroll back into pinned viewport: {b:?} vs {pvp:?}"
            );
            hit_p0 = true;
            break;
        }
    }
    assert!(hit_p0, "never shift-tabbed back to p0");
}

#[test]
fn bottom_fade_matches_scroll_fade_y_formula() {
    // Fits without overflow -> no fade.
    assert_eq!(bottom_fade_height(280.0, 16.0, 0.0, 0.0), 0.0);
    assert_eq!(bottom_fade_height(280.0, 16.0, 1.0, 0.0), 0.0);
    // Plenty below -> min(4rem, 25%) = min(64, 70) = 64.
    assert_eq!(bottom_fade_height(280.0, 16.0, 500.0, 0.0), 64.0);
    // Short viewport -> capped at 25% of viewport height.
    assert_eq!(bottom_fade_height(160.0, 16.0, 500.0, 0.0), 40.0);
    // Approaching bottom -> shrinks linearly with remaining scroll.
    assert_eq!(bottom_fade_height(280.0, 16.0, 500.0, 480.0), 20.0);
    // At bottom -> disappears.
    assert_eq!(bottom_fade_height(280.0, 16.0, 500.0, 499.0), 0.0);
    assert_eq!(bottom_fade_height(280.0, 16.0, 500.0, 500.0), 0.0);
    // Small total overflow (< 64px) clamps animation-range start to 0, so top gets full 64px.
    assert_eq!(bottom_fade_height(280.0, 16.0, 18.0, 0.0), 64.0);
    assert_eq!(bottom_fade_height(280.0, 16.0, 18.0, 9.0), 32.0);
    assert_eq!(bottom_fade_height(280.0, 16.0, 18.0, 17.5), 0.0);
}

#[gpui::test]
fn pinned_bottom_fade_appears_only_when_more_below_in_light_and_dark(cx: &mut TestAppContext) {
    for theme in [Theme::dark(), Theme::light()] {
        let want_bg = crate::view::sidebar_background(&theme);

        // Short list fits -> fade is 0.
        LAST_FADE.with(|c| c.set(None));
        let (_, _, _) = open(cx, pinned_state(3), theme);
        let (h, bg) = LAST_FADE.get().expect("pinned fade recorded");
        assert_eq!(h, 0.0, "short pinned list should not fade");
        assert_eq!(bg, want_bg);

        // Overflowing list at top -> full min(4rem, 25%) fade.
        LAST_FADE.with(|c| c.set(None));
        let (_, mut vcx, _) = open(cx, pinned_state(30), theme);
        let pvp = vcx.debug_bounds("sidebar-pinned-scroll").unwrap();
        let (h, bg) = LAST_FADE.with(|c| c.get()).expect("pinned fade recorded");
        assert!((h - 64.0).abs() <= 0.5, "expected 64px fade, got {h}");
        assert_eq!(bg, want_bg);

        // Scrolled all the way to the bottom -> fade hides.
        vcx.simulate_event(ScrollEvent {
            position: pvp.center(),
            delta: ScrollDelta::Pixels(point(px(0.0), px(-100_000.0))),
            ..ScrollEvent::default()
        });
        vcx.run_until_parked();
        let (h, _) = LAST_FADE.with(|c| c.get()).expect("pinned fade recorded");
        assert_eq!(h, 0.0, "fade must vanish at bottom of pinned list");

        // Resized short -> capped at 25% of pinned scroll viewport.
        let mut short = pinned_state(30);
        short.layout.pins_height = Some(160.0);
        let (_, mut vcx, _) = open(cx, short, theme);
        let pvp = vcx.debug_bounds("sidebar-pinned-scroll").unwrap();
        let (h, _) = LAST_FADE.with(|c| c.get()).expect("pinned fade recorded");
        let expected = (f32::from(pvp.size.height) * 0.25).min(64.0);
        assert!(
            (h - expected).abs() <= 0.5,
            "expected {expected}px fade for short viewport, got {h}"
        );
    }
}

#[gpui::test]
fn chat_row_focus_ring_is_two_px_on_keyboard_only(cx: &mut TestAppContext) {
    for theme in [Theme::dark(), Theme::light()] {
        let (window, mut vcx, _) = open(cx, chats_state(4), theme);
        let c0 = center(&mut vcx, "sidebar-chat-row-c0");
        LAST_RING.set(None);
        LAST_ROW_REVEAL.set(false);
        vcx.simulate_click(c0, Modifiers::none());
        vcx.run_until_parked();
        assert_eq!(
            LAST_RING.get(),
            None,
            "mouse click must not draw focus ring"
        );
        assert!(
            !LAST_ROW_REVEAL.get(),
            "mouse click must not reveal row action bar"
        );

        // Dispatching a key press activates keyboard modality for `:focus-visible`.
        LAST_RING.set(None);
        LAST_ROW_REVEAL.set(false);
        press(&mut vcx, "tab");
        window
            .update(&mut vcx, |_, window, cx| {
                window.focus_next(cx);
                window.refresh();
            })
            .unwrap();
        vcx.run_until_parked();
        // Walk until a chat row itself (not its menu button) holds focus.
        for _ in 0..4 {
            if LAST_RING.get().is_some() {
                break;
            }
            LAST_ROW_REVEAL.set(false);
            window
                .update(&mut vcx, |_, window, cx| {
                    window.focus_next(cx);
                    window.refresh();
                })
                .unwrap();
            vcx.run_until_parked();
        }
        assert_eq!(
            LAST_RING.get(),
            Some((2.0, theme.focus_ring(), 6.0)),
            "expected 2px inset focus ring with 6px radius"
        );
        assert!(
            LAST_ROW_REVEAL.get(),
            "keyboard focus on a chat row must reveal its trailing action bar"
        );
    }
}

#[gpui::test]
fn spinner_and_dot_center_in_same_row_mark_column(cx: &mut TestAppContext) {
    use crate::model::SessionDotState;
    let mut s = chats_state(3);
    s.clusters[0].parent.dot_state = SessionDotState::Unread;
    s.clusters[0].parent.unread = true;
    s.clusters[1].parent.dot_state = SessionDotState::Working;
    s.clusters[2].parent.dot_state = SessionDotState::NeedsInput;
    let (_, mut vcx, _) = open(cx, s, Theme::dark());
    let unread = vcx.debug_bounds("status-indicator-unread").unwrap();
    let spin = vcx.debug_bounds("status-indicator-spinner").unwrap();
    let attn = vcx.debug_bounds("status-indicator-needs-input").unwrap();
    assert!(
        (f32::from(spin.center().x) - f32::from(unread.center().x)).abs() <= 0.5,
        "spinner center {} must match unread dot center {}",
        f32::from(spin.center().x),
        f32::from(unread.center().x)
    );
    assert!(
        (f32::from(attn.center().x) - f32::from(unread.center().x)).abs() <= 0.5,
        "needs-input center must match unread dot center"
    );
}

#[gpui::test]
fn compact_spacing_shrinks_panel_project_empty_and_show_more_rows(cx: &mut TestAppContext) {
    use crate::project_model::ProjectRowModel;
    let mut s = chats_state(12);
    s.chat_list.extra.clear();
    s.pinned = vec![make_chat("p", 0, true)];
    s.projects = vec![ProjectRowModel {
        id: "empty".into(),
        name: "Empty".into(),
        expanded: true,
        ..ProjectRowModel::default()
    }];
    let compact = Theme::dark().with_compact(true);
    let (_, mut vcx, _) = open(cx, s, compact);
    let h =
        |vcx: &mut Vcx, sel: &'static str| f32::from(vcx.debug_bounds(sel).unwrap().size.height);
    assert_eq!(h(&mut vcx, "portal-new-session"), 32.0);
    assert_eq!(h(&mut vcx, "sidebar-chat-row-p0"), 30.0);
    assert_eq!(h(&mut vcx, "sidebar-project-row-empty"), 32.0);
    assert_eq!(h(&mut vcx, "sidebar-project-empty-new-empty"), 32.0);
    assert_eq!(h(&mut vcx, "sidebar-chat-row-c0"), 32.0);
    assert_eq!(h(&mut vcx, "sidebar-show-more"), 32.0);
    assert_eq!(crate::density::panel_height(&compact), 32.0);
    assert_eq!(crate::density::panel_height(&Theme::dark()), 40.0);
}
