use super::*;
use crate::model::{ClosedTabEntry, MAX_CLOSED_TABS, noop_action_handler};
use crate::overlays::render_shell_popovers;
use tab_bar_menu::{
    build_tab_context_menu_surface, render_tab_context_menu, tab_context_menu_anchor,
    tab_context_menu_model, tabs_in_order,
};

#[test]
fn tab_bar_renders_cleanly_in_noir_and_mono_skins() {
    use wings_ui::{PortalAccent, ThemeSkin};
    use {ChromeToggleState as C, Icon as I, ShellAction as A};

    let (h, s28) = (noop_action_handler(), Some(px(28.0).into()));
    let k = colors::PORTAL_RAW_BRAND_60;
    let mut state = ShellState::default();
    state.open_tab(TabItem::new("1", "Chat one"));
    let mk = |ic, st, t: &Theme, a| render_chrome_toggle("t", ic, st, t, a, &h);
    let rim = |t: &Theme| t.accent_color("portal-raw-brand-60", k);
    for base in [Theme::dark(), Theme::light()] {
        for skin in [ThemeSkin::Noir, ThemeSkin::Mono] {
            let t = base.with_skin(skin);
            let _ = render_tab_bar(&state, &t, &h).into_any_element();
            let mut e = mk(I::SidebarLeft, C::Expanded, &t, A::ToggleSidebar);
            let (s, ch) = (e.style(), Some(t.chrome_hover().into()));
            assert_eq!((s.size.width, s.size.height), (s28, s28));
            assert_eq!(s.background, ch);
            assert_eq!(s.border_color, None);
            let mut a = mk(I::SidebarRight, C::ExpandedPressed, &t, A::ToggleOverview);
            assert_eq!(a.style().background, ch);
            assert_eq!(a.style().border_color, Some(rim(&t)));
        }
    }
    let red = Theme::dark().with_accent(PortalAccent::Red);
    let mut rt = mk(I::SidebarRight, C::ExpandedPressed, &red, A::ToggleOverview);
    assert_eq!(rt.style().border_color, Some(rim(&red)));
    assert_ne!(rt.style().border_color, Some(Theme::dark().color(k)));
}

#[test]
fn view_menu_anchors_to_viewport() {
    let (ov, bw) = (viewport_overflow_menu_anchor, budgeted_pane_widths);
    let mk = |has_overview, has_sidebar| PaneBudget {
        rail_w: 200.0,
        has_sidebar,
        sidebar_w: 340.0,
        has_overview,
        overview_w: 380.0,
    };
    let (both, solo) = (mk(true, true), mk(false, true));
    assert_eq!(ov(None, 1280.0, both), (885.0, 54.0));
    assert_eq!(ov(None, 2560.0, solo), (2545.0, 54.0));
    assert_eq!(
        ov(None, 720.0, both),
        (720.0 - (15.0 + bw(720.0, both).1), 54.0)
    );
    assert_eq!(ov(Some((500.0, 60.0)), 1280.0, both), (500.0, 60.0));
    assert_eq!(ov(None, f32::NAN, solo), (DEFAULT_MENU_ANCHOR_X, 54.0));
}

fn tab_ids(state: &ShellState) -> Vec<&str> {
    state.tabs.iter().map(|t| t.id.as_str()).collect()
}

#[test]
fn toggle_pin_tab_pins_unpins_and_sorts_pinned_left() {
    let mut state = ShellState::default();
    for id in ["a", "b", "c"] {
        state.open_tab(TabItem::new(id, id.to_uppercase()));
    }
    state.apply_action(&ShellAction::OpenTabMenu("c".into(), None));
    state.apply_action(&ShellAction::TogglePinTab("c".into()));
    assert_eq!(state.tab_context_menu, None);
    assert_eq!(tab_ids(&state), vec!["c", "a", "b"]);
    assert!(state.pinned_tab_ids.contains("c") && state.tabs[0].pinned);
    assert!(!state.close_tab("c"));

    // Pinning `b` places it after `c` (stable among pinned) and before `a`.
    state.apply_action(&ShellAction::TogglePinTab("b".into()));
    assert_eq!(tab_ids(&state), vec!["c", "b", "a"]);

    // Unpinning `c` removes it from `pinned_tab_ids` and moves it after `b`.
    state.apply_action(&ShellAction::TogglePinTab("c".into()));
    assert_eq!(tab_ids(&state), vec!["b", "c", "a"]);
    assert!(!state.pinned_tab_ids.contains("c") && !state.tabs[1].pinned);

    // Unknown ID is a no-op and does not pollute `pinned_tab_ids`.
    assert!(!state.toggle_pin_tab("missing"));
    assert!(!state.pinned_tab_ids.contains("missing"));

    // Live-projected tabs reset `TabItem::pinned`; `pinned_tab_ids` still protects & orders them.
    state.tabs = vec![TabItem::new("a", "A"), TabItem::new("b", "B")];
    assert!(state.is_tab_pinned(&state.tabs[1]));
    assert!(!state.close_tab("b"));
    let vis = tabs_in_order(&state);
    assert_eq!(
        vis.iter()
            .map(|t| (t.id.as_str(), t.pinned))
            .collect::<Vec<_>>(),
        vec![("b", true), ("a", false)]
    );
}

#[test]
fn close_other_tabs_and_close_tabs_to_right_spare_target_left_and_pinned() {
    let mut state = ShellState::default();
    for id in ["p", "a", "b", "c", "d"] {
        state.open_tab(TabItem::new(id, id));
    }
    state.apply_action(&ShellAction::TogglePinTab("p".into()));
    let mut fixed = TabItem::new("fixed", "Fixed");
    fixed.closeable = false;
    state.open_tab(fixed);
    // Order: p (pinned), a, b, c, d, fixed (non-closeable).
    state.apply_action(&ShellAction::CloseTabsToRight("b".into()));
    assert_eq!(tab_ids(&state), vec!["p", "a", "b", "fixed"]);
    assert_eq!(
        state
            .closed_tabs
            .iter()
            .map(|e| e.id.as_str())
            .collect::<Vec<_>>(),
        vec!["c", "d"]
    );

    // Close others from `b` spares `b`, pinned `p`, and non-closeable `fixed`.
    state.apply_action(&ShellAction::CloseOtherTabs("b".into()));
    assert_eq!(tab_ids(&state), vec!["p", "b", "fixed"]);
    assert_eq!(state.closed_tabs.last().map(|e| e.id.as_str()), Some("a"));

    // Missing target leaves tabs intact.
    assert_eq!(state.close_other_tabs("nope"), 0);
    assert_eq!(state.close_tabs_to_right("nope"), 0);
    assert_eq!(tab_ids(&state), vec!["p", "b", "fixed"]);

    // CloseTabsToRight from a pinned tab spares pinned tabs to its right.
    let mut s2 = ShellState::default();
    for id in ["u1", "p1", "p2", "u2"] {
        s2.open_tab(TabItem::new(id, id));
    }
    s2.pinned_tab_ids.extend(["p1".into(), "p2".into()]);
    // Visual order: p1, p2, u1, u2.
    s2.apply_action(&ShellAction::CloseTabsToRight("p1".into()));
    assert_eq!(tab_ids(&s2), vec!["p1", "p2"]);
}

#[test]
fn closed_tabs_deduplicates_skips_blank_caps_at_ten_and_reopens_lifo() {
    assert_eq!(MAX_CLOSED_TABS, 10);
    let mut state = ShellState::default();
    for i in 0..12 {
        state.open_tab(TabItem::new(format!("t{i}"), format!("Tab {i}")));
        assert!(state.close_tab(&format!("t{i}")));
    }
    assert_eq!(state.closed_tabs.len(), 10);
    assert_eq!(state.closed_tabs[0].id, "t2");
    assert_eq!(state.closed_tabs[9].id, "t11");

    // Re-closing an already-recorded ID moves it to newest without duplicating.
    state.open_tab(TabItem::new("t5", "Tab 5 renamed"));
    assert!(state.close_tab("t5"));
    assert_eq!(state.closed_tabs.len(), 10);
    assert_eq!(state.closed_tabs.iter().filter(|e| e.id == "t5").count(), 1);
    assert_eq!(
        state.closed_tabs.last(),
        Some(&ClosedTabEntry {
            id: "t5".into(),
            title: "Tab 5 renamed".into(),
            pane: false,
        })
    );

    // Blank IDs are never recorded when closed.
    state.open_tab(TabItem::new("   ", "Blank"));
    assert!(state.close_tab("   "));
    assert_eq!(state.closed_tabs.len(), 10);

    // ReopenClosedTab pops LIFO and activates the reopened tab.
    state.apply_action(&ShellAction::ReopenClosedTab);
    assert_eq!(
        state
            .active_tab()
            .map(|t| (t.id.as_str(), t.title.as_str())),
        Some(("t5", "Tab 5 renamed"))
    );
    state.apply_action(&ShellAction::ReopenClosedTab);
    assert_eq!(state.active_tab().map(|t| t.id.as_str()), Some("t11"));

    // Empty history is a no-op.
    state.closed_tabs.clear();
    assert_eq!(state.reopen_closed_tab(), None);
}

#[test]
fn closed_panes_share_the_order_and_the_limit_of_closed_chats() {
    let mut state = ShellState::default();
    state.record_closed_tab("files".into(), "A chat named like a tool".into());
    state.record_closed_pane("files");
    state.record_closed_pane("review");
    state.record_closed_pane("files");
    assert_eq!(state.closed_tabs.len(), 3);
    assert_eq!(state.take_closed_pane().as_deref(), Some("files"));
    assert_eq!(state.take_closed_pane().as_deref(), Some("review"));
    // The chat below them is not a pane.
    assert_eq!(state.take_closed_pane(), None);
    assert_eq!(state.closed_tabs.len(), 1);
    state.record_closed_pane("review");
    assert_eq!(
        state.reopen_closed_tab().map(|e| e.id),
        Some("files".into())
    );
    for n in 0..12 {
        state.record_closed_pane(&n.to_string());
    }
    assert_eq!(state.closed_tabs.len(), 10);
}

#[test]
fn tab_context_menu_open_dismiss_and_row_handlers() {
    let mut state = ShellState {
        tab_menu_open: true,
        notifications_open: true,
        status_bar_menu: Some((10.0, 20.0)),
        context_usage_panel: Some((30.0, 40.0)),
        ..ShellState::default()
    };
    state.open_tab(TabItem::new("p", "Pinned"));
    state.apply_action(&ShellAction::TogglePinTab("p".into()));
    state.open_tab(TabItem::new("a", "Alpha"));
    state.open_tab(TabItem::new("b", "Beta"));

    // Opening on unknown tab leaves menu closed; opening on `a` clears peer popovers.
    state.apply_action(&ShellAction::OpenTabMenu("missing".into(), None));
    assert_eq!(state.tab_context_menu, None);
    state.apply_action(&ShellAction::OpenTabMenu("a".into(), None));
    assert_eq!(state.tab_context_menu.as_deref(), Some("a"));
    assert!(!state.tab_menu_open && !state.notifications_open);
    assert!(state.status_bar_menu.is_none() && state.context_usage_panel.is_none());

    let m_a = tab_context_menu_model(&state, "a").expect("model for a");
    assert_eq!(m_a.pin_label, strings::SIDEBAR_ROW_PIN);
    assert!((m_a.can_close, m_a.can_close_others, m_a.can_close_right) == (true, true, true));
    assert_eq!(strings::COMMON_CLOSE, "Close");
    assert_eq!(strings::ZONES_CLOSE_OTHERS, "Close others");
    assert_eq!(strings::ZONES_CLOSE_TO_RIGHT, "Close to the right");

    let h = noop_action_handler();
    for theme in [Theme::dark(), Theme::light()] {
        let before = Rc::strong_count(&h);
        let surf = build_tab_context_menu_surface(&state, "a", &theme, &h).expect("surface");
        // The four closes and Hide tab bar. A draft has no chat actions (Pin is a session verb
        // per Hermes Desktop `session-tile.tsx:1261-1271`).
        let draft = Rc::strong_count(&h) - before;
        drop(surf);
        let mut stored = state.clone();
        stored.tabs.iter_mut().for_each(|t| t.has_session = true);
        let before = Rc::strong_count(&h);
        let surf = build_tab_context_menu_surface(&stored, "a", &theme, &h).expect("surface");
        assert_eq!(Rc::strong_count(&h) - before, draft + 10);
        drop(surf);

        let layers = render_tab_menu(&state, &theme, &h).expect("context menu layers");
        assert_eq!(layers.len(), 2);
        assert_eq!(render_shell_popovers(&state, &theme, &h).len(), 2);
    }

    // Closing `b` disables `Close others` / `Close to right` on `a`.
    assert!(state.close_tab("b"));
    state.apply_action(&ShellAction::OpenTabMenu("p".into(), None));
    // Legacy saved tab pin preserves `can_close == false`, while `pin_label` follows the chat
    // session's pin state (`tab_chat.pinned`, per Desktop `session-tile.tsx:1261`).
    let m_p = tab_context_menu_model(&state, "p").expect("model for p");
    assert_eq!(m_p.pin_label, strings::SIDEBAR_ROW_PIN);
    assert!((!m_p.can_close, m_p.can_close_others, m_p.can_close_right) == (true, true, true));
    let mut chat_pinned = state.clone();
    chat_pinned.tab_chat.pinned = true;
    assert_eq!(
        tab_context_menu_model(&chat_pinned, "p")
            .expect("model for p")
            .pin_label,
        strings::SIDEBAR_ROW_UNPIN
    );

    let theme = Theme::dark();
    let before = Rc::strong_count(&h);
    let _surf = build_tab_context_menu_surface(&state, "p", &theme, &h).expect("pinned surface");
    assert!(Rc::strong_count(&h) > before);

    // Hidden tab bar or secondary nav suppresses context menu layers.
    let mut hidden = state.clone();
    hidden.show_tab_bar = false;
    assert!(render_tab_context_menu(&hidden, &theme, &h).is_none());
    let mut sec = state.clone();
    sec.active_nav = NavDestination::Settings;
    assert!(render_tab_context_menu(&sec, &theme, &h).is_none());

    // DismissTabMenu clears `tab_context_menu`.
    state.apply_action(&ShellAction::DismissTabMenu);
    assert_eq!(state.tab_context_menu, None);
    assert!(render_tab_menu(&state, &theme, &h).is_none());

    // Anchor clamps cleanly on finite, narrow, and non-finite viewport widths.
    let panes = PaneBudget {
        rail_w: 200.0,
        has_sidebar: true,
        sidebar_w: 340.0,
        has_overview: false,
        overview_w: 380.0,
    };
    let (ax0, ay0) = tab_context_menu_anchor(0, 3, 1280.0, panes);
    let (ax1, _) = tab_context_menu_anchor(1, 3, 1280.0, panes);
    assert!(ax1 > ax0 && ay0 == 54.0);
    assert!(tab_context_menu_anchor(0, 3, f32::NAN, panes).0.is_finite());

    let menu_src = include_str!("tab_bar_menu.rs");
    assert!(
        menu_src
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .all(|l| !l.contains(".absolute("))
    );
}
