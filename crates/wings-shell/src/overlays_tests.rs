use super::*;
use crate::model::{ToastTone, noop_action_handler};
use gpui::{Bounds, IntoElement, point, size};

fn deck(state: &ShellState, bottom: f32, theme: &Theme) -> Option<Deferred> {
    let fixed = move |_| (TOAST_EDGE_INSET, bottom);
    crate::toast_deck::render_toast_deck(state, fixed, theme, &noop_action_handler())
}

#[test]
fn toast_stack_builds_cleanly() {
    let mut state = ShellState::default();
    assert!(deck(&state, 16.0, &Theme::dark()).is_none());
    let mut toast = ToastItem::new("t1", "Copied", ToastTone::Success);
    toast.message = Some("Link copied to clipboard".into());
    state.toasts = vec![toast, ToastItem::new("t2", "Warning", ToastTone::Warning)];
    for t in [Theme::dark(), Theme::light()] {
        assert!(deck(&state, 44.0, &t).is_some());
    }
}

#[test]
fn toast_surface_and_region_insets_match_portal_spec() {
    assert_eq!((TOAST_EDGE_INSET, TOAST_REGION_WIDTH), (16.0, 384.0));
    assert_eq!((TOAST_REGION_PADDING, TOAST_FLOOR_GAP), (4.0, 12.0));
    let cases = [
        (true, false, None, (23.0, 52.0)),
        (false, false, None, (23.0, 18.0)),
        (true, true, None, (403.0, 52.0)),
        (true, false, Some(178.0), (23.0, 190.0)),
        (true, false, Some(f32::NAN), (23.0, 52.0)),
        (true, false, Some(-10.0), (23.0, 52.0)),
    ];
    cases
        .into_iter()
        .for_each(|(o, v, f, w)| assert_eq!(toast_region_insets(o, v, 380.0, f), w));
    let h = noop_action_handler();
    let mut sample = ShellState::default();
    sample.push_toast(ToastItem::new("t", "Copied", ToastTone::Neutral));
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -40.0] {
        assert_eq!(finite_non_neg_inset(bad), 0.0);
        assert_eq!(toast_region_insets(true, true, bad, None), (23.0, 52.0));
        let _ = deck(&sample, bad, &Theme::dark())
            .unwrap()
            .into_any_element();
    }
    let dp = |v: f32| Some(gpui::DefiniteLength::from(px(v)));
    use ToastTone as T;
    let rad = Some(px(radius::PORTAL_RADIUS_FLOATING).into());
    for t in [Theme::dark(), Theme::light()] {
        let mut tb = render_toast_body("m".into(), &t);
        let mut td = render_toast_dismiss(0, "t".into(), &t, h.clone());
        let (tbs, tds, mu) = (tb.style(), td.style(), Some(t.text_muted()));
        assert!(tbs.min_size.height == Some(px(20.0).into()) && tbs.text.color == mu);
        assert!(tbs.text.line_height == Some(relative(1.625)));
        assert_eq!(tbs.text.font_weight, Some(Theme::weight_display()));
        assert!(tds.text.color == mu && tds.size.width == Some(px(24.0).into()));
        for tone in [T::Neutral, T::Success, T::Warning, T::Danger] {
            let mut item = ToastItem::new("t", "Copied", tone);
            item.message = Some("/srv/workspaces/alpha-core".into());
            let mut row = render_toast_row(0, &item, &t, &h);
            let s = row.style();
            assert_eq!(s.background, Some(t.elevated().into()));
            assert_eq!(s.border_color, Some(t.border_floating()));
            assert_eq!(
                s.text.font_family.as_deref(),
                Some(wings_ui::theme::FONT_BODY)
            );
            assert_eq!(s.corner_radii.top_left, rad);
            let p = &s.padding;
            assert_eq!((p.left, p.right), (dp(16.0), dp(10.0)));
            assert_eq!((p.top, p.bottom), (dp(12.0), dp(12.0)));
            let _ = row.into_any_element();
        }
    }
}

#[test]
fn toast_clamp_scroll_and_viewport_status_bar_popovers() {
    let (theme, h) = (Theme::dark(), noop_action_handler());
    // Resting 1440x900 single-toast position stays strictly unshifted.
    let resting = Bounds::new(point(px(1033.0), px(695.0)), size(px(384.0), px(70.0)));
    assert_eq!(
        clamp_rect_delta(resting, size(px(1440.0), px(900.0)), TOAST_EDGE_INSET),
        point(px(0.0), px(0.0))
    );
    // Narrow 720px window with overview open (right_inset = 403 -> left = -67) clamps to +16.
    let narrow = Bounds::new(point(px(-67.0), px(478.0)), size(px(384.0), px(70.0)));
    assert_eq!(
        clamp_rect_delta(narrow, size(px(720.0), px(600.0)), TOAST_EDGE_INSET),
        point(px(83.0), px(0.0))
    );
    assert_eq!(toast_stack_max_height(820.0, 52.0, 16.0), 752.0);
    assert_eq!(toast_stack_max_height(100.0, 190.0, 16.0), 0.0);
    assert_eq!(toast_stack_max_height(f32::NAN, 52.0, 16.0), 0.0);

    // Status bar popover returns 2 deferred layers only when anchor is finite.
    let mut state = ShellState::default();
    assert!(render_shell_popovers(&state, &theme, &h).is_empty());
    state.status_bar_menu = Some((f32::NAN, 880.0));
    assert!(render_shell_popovers(&state, &theme, &h).is_empty());
    state.status_bar_menu = Some((1420.0, 888.0));
    assert_eq!(render_shell_popovers(&state, &theme, &h).len(), 2);
}

#[test]
fn status_bar_menu_viewport_heights_fit_900_and_shrink_above_bar() {
    use crate::status_bar::{
        STATUS_BAR_BAND_HEIGHT, STATUS_BAR_ITEMS, STATUS_BAR_MENU_GAP, STATUS_BAR_MENU_MARGIN,
        STATUS_BAR_MENU_WIDTH, build_status_bar_menu_surface, clamp_status_bar_menu_anchor,
        estimated_status_bar_menu_height,
    };

    assert_eq!(STATUS_BAR_ITEMS.len(), 12);
    assert_eq!(estimated_status_bar_menu_height(12), 562.0);

    // At vh = 900, all 12 rows (384px) fit cleanly without list truncation.
    let (list_900, cap_900) = status_bar_menu_viewport_heights(900.0, true);
    assert_eq!((list_900, cap_900), (654.0, 562.0));
    assert!(list_900 >= 12.0 * MENU_ROW_MIN_HEIGHT);
    let (lx, by) = clamp_status_bar_menu_anchor(
        (1420.0, 888.0),
        (STATUS_BAR_MENU_WIDTH, cap_900),
        (1440.0, 900.0),
        true,
    );
    assert_eq!((lx, by), (1176.0, 854.0));
    assert!(by - cap_900 >= STATUS_BAR_MENU_MARGIN);

    // At vh = 520, 500, and 400 with open status bar, menu shrinks and sits above the bar.
    for (vh, want_list, want_cap, want_bottom) in [
        (520.0, 274.0, 466.0, 474.0),
        (500.0, 254.0, 446.0, 454.0),
        (400.0, 154.0, 346.0, 354.0),
    ] {
        let (list_h, cap_h) = status_bar_menu_viewport_heights(vh, true);
        assert_eq!((list_h, cap_h), (want_list, want_cap), "vh={vh}");
        let (_, bottom_y) = clamp_status_bar_menu_anchor(
            (1420.0, vh - 12.0),
            (STATUS_BAR_MENU_WIDTH, cap_h),
            (1440.0, vh),
            true,
        );
        assert_eq!(bottom_y, want_bottom, "vh={vh}");
        assert!(bottom_y <= vh - STATUS_BAR_BAND_HEIGHT - STATUS_BAR_MENU_GAP);
        assert!(bottom_y - cap_h >= STATUS_BAR_MENU_MARGIN);
    }

    // Closed status bar and degenerate/tiny heights clamp cleanly.
    let (list_400_closed, cap_400_closed) = status_bar_menu_viewport_heights(400.0, false);
    assert_eq!((list_400_closed, cap_400_closed), (186.0, 378.0));
    let (_, by_closed) = clamp_status_bar_menu_anchor(
        (1420.0, 388.0),
        (STATUS_BAR_MENU_WIDTH, cap_400_closed),
        (1440.0, 400.0),
        false,
    );
    assert_eq!(by_closed, 386.0);
    assert_eq!(status_bar_menu_viewport_heights(100.0, true), (32.0, 224.0));
    for bad in [f32::NAN, f32::INFINITY, 0.0, -50.0] {
        assert_eq!(
            status_bar_menu_list_max_height(bad, true),
            STATUS_BAR_MENU_LIST_DEFAULT_MAX_HEIGHT
        );
    }

    // Surface and popover helpers wire viewport heights cleanly.
    let (state, theme, h) = (ShellState::default(), Theme::dark(), noop_action_handler());
    let _ = build_status_bar_menu_surface(&state, &theme, &h).into_any_element();
    let overlays_src = include_str!("overlays.rs");
    let pop_body = overlays_src
        .split("fn render_viewport_status_bar_menu(")
        .nth(1)
        .and_then(|r| {
            r.split("\n/// Renders all open shell-level popovers")
                .next()
        })
        .expect("render_viewport_status_bar_menu");
    assert!(pop_body.contains("status_bar_menu_viewport_heights"));
    let menu_src = include_str!("status_bar_menu.rs");
    assert!(menu_src.contains("lazy_in_viewport"));
    assert!(menu_src.contains("pub(crate) fn build_status_bar_menu_surface_with_max_h"));
    assert!(menu_src.contains("pub fn build_status_bar_menu_surface("));
}

#[test]
fn anchored_tab_menu_guards_non_finite_anchors_and_clamps_gutters() {
    use crate::frame::PaneBudget;
    use crate::tab_bar::{render_tab_menu, resolved_tab_menu_anchor};
    use wings_ui::menu::MENU_VIEWPORT_MARGIN;

    let solo = PaneBudget {
        rail_w: 200.0,
        has_sidebar: true,
        sidebar_w: 340.0,
        has_overview: false,
        overview_w: 380.0,
    };
    let both = PaneBudget {
        has_overview: true,
        ..solo
    };
    let inset12 = Some(px(12.0));
    let expected = resolved_tab_menu_anchor(None, 1280.0, inset12, solo);
    assert_eq!(expected, (1260.0, 54.0));
    for bad in [
        Some((f32::NAN, 54.0)),
        Some((500.0, f32::NAN)),
        Some((f32::INFINITY, 54.0)),
        Some((f32::NEG_INFINITY, 54.0)),
    ] {
        assert_eq!(
            resolved_tab_menu_anchor(bad, 1280.0, inset12, solo),
            expected
        );
        assert_eq!(
            resolved_tab_menu_anchor(bad, 100.0, inset12, both),
            (80.0, 54.0)
        );
    }
    // Resting anchors with no client inset stay unchanged; non-finite/overflow inset ignored.
    assert_eq!(
        resolved_tab_menu_anchor(None, 1440.0, None, solo),
        (1425.0, 54.0)
    );
    assert_eq!(
        resolved_tab_menu_anchor(None, 1280.0, None, both),
        (885.0, 54.0)
    );
    assert_eq!(
        resolved_tab_menu_anchor(Some((228.0, 54.0)), 1440.0, inset12, solo),
        (228.0, 54.0)
    );
    for bad_inset in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -10.0] {
        assert_eq!(
            viewport_effective_margin(MENU_VIEWPORT_MARGIN, Some(px(bad_inset))),
            MENU_VIEWPORT_MARGIN
        );
    }

    // ViewportClamped deltas cover gutter edges (left, right, top, bottom) plus client inset.
    let m8 = viewport_effective_margin(MENU_VIEWPORT_MARGIN, None);
    let m20 = viewport_effective_margin(MENU_VIEWPORT_MARGIN, inset12);
    assert_eq!((m8, m20), (8.0, 20.0));
    let vp = size(px(1440.0), px(900.0));
    let left_gutter = Bounds::new(point(px(4.0), px(60.0)), size(px(224.0), px(200.0)));
    assert_eq!(
        clamp_rect_delta(left_gutter, vp, m8),
        point(px(4.0), px(0.0))
    );
    assert_eq!(
        clamp_rect_delta(left_gutter, vp, m20),
        point(px(16.0), px(0.0))
    );
    let right_gutter = Bounds::new(point(px(1214.0), px(60.0)), size(px(224.0), px(200.0)));
    assert_eq!(
        clamp_rect_delta(right_gutter, vp, m20),
        point(px(-18.0), px(0.0))
    );
    let top_gutter = Bounds::new(point(px(400.0), px(2.0)), size(px(224.0), px(200.0)));
    assert_eq!(
        clamp_rect_delta(top_gutter, vp, m20),
        point(px(0.0), px(18.0))
    );
    let bot_gutter = Bounds::new(point(px(400.0), px(806.0)), size(px(224.0), px(90.0)));
    assert_eq!(
        clamp_rect_delta(bot_gutter, vp, m8),
        point(px(0.0), px(-4.0))
    );
    assert_eq!(
        clamp_rect_delta(bot_gutter, vp, m20),
        point(px(0.0), px(-16.0))
    );
    let resting = Bounds::new(point(px(1201.0), px(60.0)), size(px(224.0), px(200.0)));
    assert_eq!(clamp_rect_delta(resting, vp, m8), point(px(0.0), px(0.0)));

    let mut state = ShellState {
        tab_menu_open: true,
        tab_menu_anchor: Some((f32::NAN, 54.0)),
        ..ShellState::default()
    };
    let (theme, h) = (Theme::dark(), noop_action_handler());
    assert!(render_tab_menu(&state, &theme, &h).is_some());
    state.tab_menu_anchor = Some((228.0, 54.0));
    assert!(render_tab_menu(&state, &theme, &h).is_some());
    let tab_src = include_str!("tab_bar.rs");
    let render_body = tab_src
        .split("impl RenderOnce for AnchoredTabMenu")
        .nth(1)
        .and_then(|r| {
            r.split("\npub(crate) fn build_overflow_menu_surface(")
                .next()
        })
        .expect("AnchoredTabMenu::render");
    assert!(render_body.contains("resolved_tab_menu_anchor"));
    assert!(render_body.contains("clamp_to_viewport(MENU_VIEWPORT_MARGIN"));
}

#[test]
fn frame_toast_insets_and_resize_sash_use_budgeted_widths() {
    use crate::frame::{
        PaneBudget, ShellFrame, sash_width_for_viewport, toast_insets_for_viewport,
    };
    use crate::sash::{SashEdge, compute_resized_width};

    let wide = PaneBudget {
        rail_w: 200.0,
        has_sidebar: true,
        sidebar_w: 480.0,
        has_overview: true,
        overview_w: 560.0,
    };
    // At vw = 1000, eff_sw = 254 and eff_ow = 298 -> toast right = 298 + 23 = 321 (not 583).
    assert_eq!(
        toast_insets_for_viewport(1000.0, true, None, wide),
        (321.0, 52.0)
    );
    assert_eq!(
        sash_width_for_viewport(SashEdge::Sidebar, 1000.0, wide),
        254.0
    );
    assert_eq!(
        sash_width_for_viewport(SashEdge::Overview, 1000.0, wide),
        298.0
    );
    assert_eq!(
        sash_width_for_viewport(SashEdge::Sidebar, 1280.0, wide),
        384.0
    );
    assert_eq!(
        sash_width_for_viewport(SashEdge::Overview, 1280.0, wide),
        448.0
    );

    // At vw = 720 with solo sidebar = 480, eff_sw = 272 -> dragging narrower starts immediately.
    let solo = PaneBudget {
        has_overview: false,
        ..wide
    };
    assert_eq!(
        toast_insets_for_viewport(720.0, true, None, solo),
        (23.0, 52.0)
    );
    let sw720 = sash_width_for_viewport(SashEdge::Sidebar, 720.0, solo);
    assert_eq!(sw720, 272.0);
    assert_eq!(
        compute_resized_width(SashEdge::Sidebar, sw720, -10.0),
        262.0
    );

    // Resting 1440 and 1200 default panes remain completely unchanged.
    let def = PaneBudget {
        rail_w: 200.0,
        has_sidebar: true,
        sidebar_w: 340.0,
        has_overview: true,
        overview_w: 380.0,
    };
    for vw in [1440.0, 1200.0] {
        assert_eq!(
            toast_insets_for_viewport(vw, true, None, def),
            (403.0, 52.0)
        );
        assert_eq!(sash_width_for_viewport(SashEdge::Sidebar, vw, def), 340.0);
        assert_eq!(sash_width_for_viewport(SashEdge::Overview, vw, def), 380.0);
    }
    assert_eq!(
        toast_insets_for_viewport(f32::NAN, true, None, wide),
        (583.0, 52.0)
    );
    assert_eq!(
        sash_width_for_viewport(SashEdge::Sidebar, f32::NAN, wide),
        480.0
    );
    assert_eq!(
        sash_width_for_viewport(SashEdge::Overview, f32::NAN, wide),
        560.0
    );

    let mut state = ShellState {
        sidebar_open: true,
        overview_open: true,
        sidebar_width: 480.0,
        overview_width: 560.0,
        ..ShellState::default()
    };
    state.push_toast(ToastItem::new("t1", "Saved", ToastTone::Success));
    let (theme, h) = (Theme::dark(), noop_action_handler());
    let _ = ShellFrame::new()
        .sidebar(div())
        .overview(div())
        .build(&state, div(), &theme, &h)
        .into_any_element();
}

#[test]
fn interactive_list_button_ids_include_stable_item_id() {
    use gpui::ElementId;

    let (theme, handler) = (Theme::dark(), noop_action_handler());
    let name = |s: &str| Some(ElementId::Name(SharedString::from(s.to_owned())));

    let mut td_a = render_toast_dismiss(0, "t-a".into(), &theme, handler.clone());
    let mut td_b = render_toast_dismiss(0, "t-b".into(), &theme, handler.clone());
    assert_eq!(
        td_a.interactivity().element_id,
        name("portal-toast-dismiss-0-t-a")
    );
    assert_eq!(
        td_b.interactivity().element_id,
        name("portal-toast-dismiss-0-t-b")
    );

    let mk_toast = |id: &str| {
        let mut t = ToastItem::new(id, "Archived", ToastTone::Neutral);
        t.action_label = Some("Undo".into());
        t.action_command = Some("session.undo".into());
        t
    };
    let mut ta_a =
        crate::toast_actions::render_toast_action(0, &mk_toast("t-a"), &theme, &handler).unwrap();
    let mut ta_b =
        crate::toast_actions::render_toast_action(0, &mk_toast("t-b"), &theme, &handler).unwrap();
    assert_eq!(
        ta_a.interactivity().element_id,
        name("portal-toast-action-0-t-a")
    );
    assert_eq!(
        ta_b.interactivity().element_id,
        name("portal-toast-action-0-t-b")
    );

    let mut nd_a = notification_tray::build_dismiss_button(0, "n-a", &theme, &handler);
    let mut nd_b = notification_tray::build_dismiss_button(0, "n-b", &theme, &handler);
    assert_eq!(
        nd_a.interactivity().element_id,
        name("portal-notif-dismiss-0-n-a")
    );
    assert_eq!(
        nd_b.interactivity().element_id,
        name("portal-notif-dismiss-0-n-b")
    );

    let mut na_a =
        notification_tray::build_activate_button(0, "n-a", "Open".into(), &theme, &handler);
    let mut na_b =
        notification_tray::build_activate_button(0, "n-b", "Open".into(), &theme, &handler);
    assert_eq!(
        na_a.interactivity().element_id,
        name("portal-notif-activate-0-n-a")
    );
    assert_eq!(
        na_b.interactivity().element_id,
        name("portal-notif-activate-0-n-b")
    );
}

#[test]
fn collapsed_nav_rail_fits_520px_and_keeps_resting_metrics() {
    use crate::nav_rail::{
        RAIL_BODY_BOTTOM_PAD, RAIL_COMPACT_VIEWPORT_HEIGHT, RAIL_GAP_COMPACT,
        RAIL_HEADER_MB_COLLAPSED, RAIL_ROW_HEIGHT_EXPANDED, RAIL_TILE_SIZE, RAIL_TILE_SIZE_COMPACT,
        collapsed_rail_metrics, rail_top_inset,
    };
    use crate::status_bar::STATUS_BAR_BAND_HEIGHT;

    let total_h = |is_macos: bool, top: usize, bottom: usize, (tile, gap): (f32, f32)| {
        let stack = |n: usize| n as f32 * tile + n.saturating_sub(1) as f32 * gap;
        rail_top_inset(is_macos)
            + RAIL_ROW_HEIGHT_EXPANDED
            + RAIL_HEADER_MB_COLLAPSED
            + 2.0 * spacing::PORTAL_RAIL_GAP
            + RAIL_BODY_BOTTOM_PAD
            + stack(top)
            + stack(bottom)
    };

    assert_eq!(RAIL_COMPACT_VIEWPORT_HEIGHT, 600.0);
    assert_eq!((RAIL_TILE_SIZE, spacing::PORTAL_RAIL_GAP), (40.0, 8.0));
    assert_eq!((RAIL_TILE_SIZE_COMPACT, RAIL_GAP_COMPACT), (32.0, 4.0));
    for vh in [
        600.0,
        800.0,
        900.0,
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        0.0,
        -120.0,
    ] {
        assert_eq!(collapsed_rail_metrics(vh), (40.0, 8.0), "vh={vh}");
    }
    for vh in [480.0, 520.0, 599.0] {
        assert_eq!(collapsed_rail_metrics(vh), (32.0, 4.0), "vh={vh}");
    }

    // Resting metrics (1440x900 / 1200x800 / >= 600): fit >= 600, overflow 520 on macOS by 20px (7+2).
    let rest = collapsed_rail_metrics(900.0);
    assert_eq!(total_h(true, 7, 2, rest), 540.0);
    assert_eq!(total_h(true, 7, 3, rest), 588.0);
    assert_eq!(total_h(false, 7, 2, rest), 504.0);
    assert_eq!(total_h(false, 7, 3, rest), 552.0);
    assert!(total_h(true, 7, 3, rest) <= RAIL_COMPACT_VIEWPORT_HEIGHT);

    // Compact metrics (< 600): all 7 top (incl. Inbox) + 3 bottom fit 520px (and 520 - 40 = 480px).
    let compact = collapsed_rail_metrics(520.0);
    assert_eq!(total_h(true, 7, 2, compact), 440.0);
    assert_eq!(total_h(true, 7, 3, compact), 476.0);
    assert_eq!(total_h(false, 7, 2, compact), 404.0);
    assert_eq!(total_h(false, 7, 3, compact), 440.0);
    for is_macos in [true, false] {
        for bottom in [2, 3] {
            let h = total_h(is_macos, 7, bottom, compact);
            assert!(h <= 520.0, "is_macos={is_macos} bottom={bottom} h={h}");
            assert!(
                h <= 520.0 - STATUS_BAR_BAND_HEIGHT,
                "is_macos={is_macos} bottom={bottom} h={h}"
            );
        }
    }

    // Folded tiles apply the supplied size; unfolded rows stay fixed at 32px height.
    for (tile, gap) in [rest, compact] {
        let look = |p| crate::rail_row::RailLook::new(p, (tile, gap), false);
        assert_eq!((look(0.0).height(), look(0.0).gap()), (tile, gap));
        assert_eq!(look(1.0).height(), RAIL_ROW_HEIGHT_EXPANDED);
    }

    let src = include_str!("nav_rail.rs");
    let body = src
        .split("pub fn render_nav_rail(")
        .nth(1)
        .and_then(|r| r.split("\n#[cfg(test)]").next())
        .expect("render_nav_rail body");
    assert!(body.contains("lazy_in_viewport"));
    assert!(body.contains("collapsed_rail_metrics"));
}
