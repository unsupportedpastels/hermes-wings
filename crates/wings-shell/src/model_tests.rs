use super::*;

#[test]
fn nav_destination_native_vs_secondary_mapping() {
    assert!(is_native_surface(NavDestination::Chats) && NavDestination::Chats.is_native());
    let sec = NavDestination::ALL
        .iter()
        .filter(|d| !is_native_surface(**d))
        .count();
    assert_eq!((NavDestination::ALL.len(), sec), (14, 13));
    for d in NavDestination::ALL {
        assert!(!d.id().is_empty() && !d.label().is_empty());
        assert_eq!(d.is_native(), *d == NavDestination::Chats);
    }
}

#[test]
fn shell_state_tab_and_action_operations() {
    let mut s = ShellState::default();
    assert!(s.active_tab().is_none());
    let mut pinned = TabItem::new("home", "Home");
    pinned.pinned = true;
    s.open_tab(pinned);
    s.open_tab(TabItem::new("t1", "First"));
    let mut t2 = TabItem::new("t2", "Second");
    (t2.unread, t2.status) = (true, TabActivity::Unread);
    s.open_tab(t2);
    assert_eq!(s.tabs.len(), 3);
    let a2 = s.active_tab().expect("active");
    assert_eq!(
        (a2.id.as_str(), a2.unread, a2.status),
        ("t2", false, TabActivity::Idle)
    );
    // Re-opening an existing tab activates without duplicating; live status stays intact.
    let mut live = TabItem::new("t3", "Third");
    live.status = TabActivity::Working;
    assert_eq!(s.open_tab(live).status, TabActivity::Working);
    s.open_tab(TabItem::new("t1", "First"));
    assert_eq!(
        (s.tabs.len(), s.active_tab().map(|t| t.id.as_str())),
        (4, Some("t1"))
    );
    // Re-marking t2 unread then selecting clears both unread flag and status.
    (s.tabs[2].unread, s.tabs[2].status) = (true, TabActivity::Unread);
    assert!(s.select_tab("t2") && !s.active_tab().expect("active").unread);
    assert_eq!(s.active_tab().expect("active").status, TabActivity::Idle);
    assert!(!s.select_tab("missing") && !s.close_tab("home") && !s.close_tab("missing"));
    // Closing active tab clears unread/Unread on newly activated neighbor (right and left).
    (s.tabs[3].unread, s.tabs[3].status) = (true, TabActivity::Unread);
    assert!(s.close_tab("t2"));
    let a3 = s.active_tab().expect("active");
    assert_eq!(
        (a3.id.as_str(), a3.unread, a3.status),
        ("t3", false, TabActivity::Idle)
    );
    (s.tabs[1].unread, s.tabs[1].status) = (true, TabActivity::Unread);
    assert!(s.close_tab("t3"));
    let a1 = s.active_tab().expect("active");
    assert_eq!(
        (a1.id.as_str(), a1.unread, a1.status),
        ("t1", false, TabActivity::Idle)
    );
    // Local state toggles via apply_action (rail defaults expanded per Desktop 519585b).
    assert!(!s.rail_collapsed);
    s.apply_action(&ShellAction::ToggleRail);
    assert!(s.rail_collapsed);
    s.apply_action(&ShellAction::ToggleRail);
    s.apply_action(&ShellAction::ToggleSidebar);
    s.apply_action(&ShellAction::ToggleOverview);
    s.apply_action(&ShellAction::ToggleStatusBar);
    assert!(!s.rail_collapsed && !s.sidebar_open && s.overview_open && !s.status_bar_open);
    s.apply_action(&ShellAction::OpenCommandPalette);
    assert!(s.command_palette_open);
    s.apply_action(&ShellAction::CloseCommandPalette);
    assert!(!s.command_palette_open);
    s.push_toast(ToastItem::new("n1", "Saved", ToastTone::Success));
    s.push_toast(ToastItem::new("n1", "Saved again", ToastTone::Success));
    assert_eq!(
        (s.toasts.len(), s.toasts[0].title.as_str()),
        (1, "Saved again")
    );
    s.apply_action(&ShellAction::DismissToast("n1".into()));
    assert!(s.toasts.is_empty());
    assert_eq!(
        [0, 7, 99, 140].map(format_unread_badge),
        [
            None,
            Some("7".into()),
            Some("99".into()),
            Some("99+".into())
        ]
    );
}

#[test]
fn push_toast_caps_at_max_toasts() {
    assert_eq!(MAX_TOASTS, 50);
    let mut s = ShellState::default();
    for i in 0..MAX_TOASTS {
        s.push_toast(ToastItem::new(
            format!("t{i}"),
            format!("T{i}"),
            ToastTone::Neutral,
        ));
    }
    // Replacing an existing entry at capacity does not evict or grow.
    s.push_toast(ToastItem::new("t10", "Updated", ToastTone::Warning));
    assert_eq!(
        (
            s.toasts.len(),
            s.toasts[0].id.as_str(),
            s.toasts[10].title.as_str()
        ),
        (50, "t0", "Updated")
    );
    // Inserting a new entry evicts the oldest entry.
    s.push_toast(ToastItem::new("t50", "Newest", ToastTone::Success));
    assert_eq!(
        (
            s.toasts.len(),
            s.toasts[0].id.as_str(),
            s.toasts[49].id.as_str()
        ),
        (50, "t1", "t50")
    );
    // Externally oversized vector drains down to MAX_TOASTS on new insert.
    s.toasts
        .extend((51..55).map(|i| ToastItem::new(format!("t{i}"), "x", ToastTone::Neutral)));
    s.push_toast(ToastItem::new("t55", "last", ToastTone::Neutral));
    assert_eq!(
        (
            s.toasts.len(),
            s.toasts[0].id.as_str(),
            s.toasts[49].id.as_str()
        ),
        (50, "t6", "t55")
    );
}

#[test]
fn pane_width_clamping_rejects_non_finite_and_actions_update_state() {
    assert_eq!(
        (
            MIN_SIDEBAR_WIDTH,
            MAX_SIDEBAR_WIDTH,
            DEFAULT_SIDEBAR_WIDTH_PX
        ),
        (240.0, 480.0, 340.0)
    );
    assert_eq!(
        (
            MIN_OVERVIEW_WIDTH,
            MAX_OVERVIEW_WIDTH,
            DEFAULT_OVERVIEW_WIDTH_PX
        ),
        (300.0, 560.0, 380.0)
    );
    assert_eq!(
        [120.0, 360.0, 900.0].map(clamp_sidebar_width),
        [MIN_SIDEBAR_WIDTH, 360.0, MAX_SIDEBAR_WIDTH]
    );
    assert_eq!(
        [120.0, 420.0, 900.0].map(clamp_overview_width),
        [MIN_OVERVIEW_WIDTH, 420.0, MAX_OVERVIEW_WIDTH]
    );
    let mut s = ShellState::default();
    assert_eq!(
        (s.sidebar_width, s.overview_width),
        (DEFAULT_SIDEBAR_WIDTH_PX, DEFAULT_OVERVIEW_WIDTH_PX)
    );
    s.apply_action(&ShellAction::ResizeSidebar(410.0));
    s.apply_action(&ShellAction::ResizeOverview(500.0));
    assert_eq!((s.sidebar_width, s.overview_width), (410.0, 500.0));
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(clamp_sidebar_width(bad), DEFAULT_SIDEBAR_WIDTH_PX);
        assert_eq!(clamp_overview_width(bad), DEFAULT_OVERVIEW_WIDTH_PX);
        s.apply_action(&ShellAction::ResizeSidebar(bad));
        s.apply_action(&ShellAction::ResizeOverview(bad));
    }
    assert_eq!((s.sidebar_width, s.overview_width), (410.0, 500.0));
    s.apply_action(&ShellAction::ResizeSidebar(10.0));
    s.apply_action(&ShellAction::ResizeOverview(9999.0));
    assert_eq!(
        (s.sidebar_width, s.overview_width),
        (MIN_SIDEBAR_WIDTH, MAX_OVERVIEW_WIDTH)
    );
    s.apply_action(&ShellAction::ResetPaneWidths);
    assert_eq!(
        (s.sidebar_width, s.overview_width),
        (DEFAULT_SIDEBAR_WIDTH_PX, DEFAULT_OVERVIEW_WIDTH_PX)
    );
}

#[test]
fn context_usage_panel_toggle_rejects_suppressed_and_clears_on_open_tab() {
    let mut st = ShellState::default();
    assert!(st.hidden_items.contains("context-usage") && st.context_usage_panel.is_none());
    let open = ShellAction::ToggleContextUsagePanel(Some((1200.0, 868.0)));
    st.apply_action(&open);
    assert_eq!(st.context_usage_panel, None);

    st.hidden_items.remove("context-usage");
    st.status_bar_open = false;
    st.apply_action(&open);
    assert_eq!(st.context_usage_panel, None);

    st.status_bar_open = true;
    st.command_palette_open = true;
    st.apply_action(&open);
    assert_eq!(st.context_usage_panel, None);
    st.command_palette_open = false;

    st.status_bar_menu = Some((100.0, 200.0));
    (st.notifications_open, st.tab_menu_open) = (true, true);
    st.apply_action(&open);
    assert_eq!(st.context_usage_panel, Some((1200.0, 868.0)));
    assert!(st.status_bar_menu.is_none() && !st.notifications_open && !st.tab_menu_open);

    st.open_tab(TabItem::new("new-tab", "New"));
    assert_eq!(st.context_usage_panel, None);
    st.apply_action(&open);
    st.apply_action(&open);
    assert_eq!(st.context_usage_panel, None);
    st.apply_action(&ShellAction::ToggleContextUsagePanel(None));
    assert!(st.context_usage_panel.is_some());
    st.apply_action(&ShellAction::CloseContextUsagePanel);
    st.apply_action(&ShellAction::CloseContextUsagePanel);
    assert_eq!(st.context_usage_panel, None);

    for act in [
        ShellAction::OpenCommandPalette,
        ShellAction::ToggleTabMenu,
        ShellAction::ToggleStatusBar,
        ShellAction::SelectNav(NavDestination::Settings),
    ] {
        let mut s = ShellState {
            context_usage_panel: Some((900.0, 868.0)),
            ..st.clone()
        };
        s.apply_action(&act);
        assert_eq!(s.context_usage_panel, None, "{act:?}");
    }
}
