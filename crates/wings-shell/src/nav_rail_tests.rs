use super::*;
use crate::model::noop_action_handler;
use gpui::{IntoElement, WhiteSpace};
use wings_ui::window::MAC_SAFE_TOP;

#[test]
fn nav_rail_icon_mapping_and_item_counts() {
    let mut state = ShellState::default();
    use NavDestination as D;
    for (dest, phase, want) in [
        (D::Chats, None, Icon::Chats),
        (D::Agents, None, Icon::Bot),
        (D::Connections, None, Icon::Connections),
        (D::Market, None, Icon::Plug),
        (D::Library, None, Icon::Files),
        (D::Routines, None, Icon::Clock),
        (D::Inbox, None, Icon::Inbox),
        (D::Notifications, None, Icon::Bell),
        (D::Updates, Some(UpdatePhase::Available), Icon::Updates),
        (D::Updates, Some(UpdatePhase::Installing), Icon::UpdatesSync),
        (D::Updates, Some(UpdatePhase::Ready), Icon::UpdatesSync),
        (D::Settings, None, Icon::Settings),
    ] {
        assert_eq!(nav_icon(dest, phase), want);
    }

    assert_eq!(
        (top_nav_items(&state).len(), bottom_nav_items(&state).len()),
        (7, 2)
    );
    state.show_inbox = false;
    assert_eq!(top_nav_items(&state).len(), 6);
    (state.update_phase, state.unread_notifications) = (Some(UpdatePhase::Available), 3);
    let b = bottom_nav_items(&state);
    assert!(b.len() == 3 && b[0].icon == Icon::Bell && b[0].news_dot);
    assert!(b[1].icon == Icon::Updates && b[1].news_dot && b[2].icon == Icon::Settings);
    state.update_phase = Some(UpdatePhase::Installing);
    let bi = bottom_nav_items(&state);
    assert!(bi[1].icon == Icon::UpdatesSync && !bi[1].news_dot);
}

#[test]
fn nav_rail_geometry_and_themes_render_cleanly() {
    let handler = noop_action_handler();
    for theme in [Theme::dark(), Theme::light()] {
        for collapsed in [true, false] {
            for is_macos in [true, false] {
                let state = ShellState {
                    rail_collapsed: collapsed,
                    is_macos,
                    inbox_unread: 12,
                    routines_attention: 1,
                    unread_notifications: 105,
                    update_phase: Some(UpdatePhase::Ready),
                    ..ShellState::default()
                };
                let mut rail = render_nav_rail(&state, &theme, &handler);
                let rs = rail.style();
                assert_eq!(rs.size.width, Some(px(rail_width(collapsed)).into()));
                assert_eq!(rs.background, Some(theme.canvas().into()));
                assert_eq!(rs.border_widths.right, None);
                let _ = rail.into_any_element();
            }
        }
    }
    assert_eq!((rail_width(true), rail_width(false)), (80.0, 200.0));
    assert_eq!((RAIL_TOP_MACOS, rail_top_inset(true)), (56.0, 56.0));
    const { assert!(RAIL_TOP_MACOS >= MAC_SAFE_TOP) };
    assert_eq!((rail_top_inset(false), RAIL_TILE_SIZE), (20.0, 40.0));
    assert_eq!(
        (
            radius::PORTAL_RADIUS_FLOATING,
            radius::PORTAL_RADIUS_SURFACE
        ),
        (8.0, 6.0)
    );
}

#[test]
fn expanded_brand_header_wordmark_never_truncates() {
    let theme = Theme::dark();
    let handler = noop_action_handler();

    let mut wordmark = render_brand_wordmark(&theme);
    assert_eq!(wordmark.style().flex_grow, Some(0.0));
    assert_eq!(wordmark.style().flex_shrink, Some(0.0));
    assert_eq!(wordmark.style().text.white_space, Some(WhiteSpace::Nowrap));
    assert_eq!(wordmark.style().text.text_overflow, None);
    assert_eq!(
        wordmark.style().text.font_family.as_deref(),
        Some(wings_ui::theme::FONT_DISPLAY)
    );
    assert_eq!(wordmark.style().text.font_size, Some(px(20.0).into()));
    assert_eq!(RAIL_BRAND_WORDMARK, "Hermes Agent");

    // Expanded header uses `padding-inline-start: 6px` and `0` trailing pad
    // (`portal-shell.css:348-349`), leaving 106px for the wordmark inside 200px.
    let mut expanded =
        render_brand_header(RailLook::new(1.0, (40.0, 8.0), false), &theme, &handler);
    assert_eq!(expanded.style().padding.left, Some(px(6.0).into()));
    assert_eq!(expanded.style().padding.right, None);
    let available =
        RAIL_EXPANDED_WIDTH - 2.0 * spacing::PORTAL_SPACE_COMPACT - 6.0 - BRAND_BADGE_WIDTH - 44.0;
    assert_eq!(available, 106.0);

    let _ = wordmark.into_any_element();
    let _ = expanded.into_any_element();
}

#[test]
fn brand_badge_and_alert_pip_match_portal_geometry() {
    use gpui::{Overflow, SvgRenderer};
    use std::sync::Arc;
    use wings_ui::WingsAssets;

    let handler = noop_action_handler();
    assert_eq!(BRAND_WING_ICON, Icon::HermesWingMask);
    assert_eq!(BRAND_BADGE_WIDTH, 20.0);
    assert_eq!(BRAND_BADGE_HEIGHT, 28.0);
    assert_eq!(BRAND_WING_WIDTH, 12.0);
    assert_eq!(BRAND_WING_HEIGHT, 24.0);
    assert_eq!(BRAND_WING_ROTATE_DEG, 15.0);

    let renderer = SvgRenderer::new(Arc::new(WingsAssets::new()));
    let mask_frame = renderer
        .render_single_frame(Icon::HermesWingMask.svg_bytes(), 1.0)
        .expect("resvg parses and renders hermes-wing-mask.svg");
    let wing_frame = renderer
        .render_single_frame(Icon::HermesWing.svg_bytes(), 1.0)
        .expect("resvg parses and renders hermes-wing.svg");
    assert_eq!(mask_frame.size(0), wing_frame.size(0));
    let (mask_pixels, _) = mask_frame
        .as_bytes(0)
        .expect("mask frame bytes")
        .as_chunks::<4>();
    let (wing_pixels, _) = wing_frame
        .as_bytes(0)
        .expect("wing frame bytes")
        .as_chunks::<4>();
    let mask_opaque = mask_pixels.iter().filter(|px| px[3] >= 128).count();
    let wing_opaque = wing_pixels.iter().filter(|px| px[3] >= 128).count();
    // At an antialiased edge with cutout coverage `a = 1 - c`, `path[1]` (`#0000F2`)
    // and `path[2]` (`#000` at 0.8 alpha) attenuate `#F2F2F2` (`R = 242`) to
    // `242 * (1 - c) * (1 - 0.8 * c)` (~73 at `c = 0.5`). Verify zero full-coverage
    // disagreement and tight mid-coverage agreement across the rendered frame.
    let xor_diff = mask_pixels
        .iter()
        .zip(wing_pixels)
        .filter(|(m, w)| (m[3] >= 128) != (w[2] >= 73))
        .count();
    let hard_xor = mask_pixels
        .iter()
        .zip(wing_pixels)
        .filter(|(m, w)| (m[3] == 255 && w[2] == 0) || (m[3] == 0 && w[2] >= 240))
        .count();
    assert!(mask_opaque > 0 && mask_opaque < wing_opaque);
    assert_eq!(hard_xor, 0);
    assert!(xor_diff * 20 < mask_opaque);

    for theme in [Theme::dark(), Theme::light()] {
        let mut badge = render_brand_badge(false, &theme, &handler);
        assert_eq!(badge.style().size.width, Some(px(BRAND_BADGE_WIDTH).into()));
        assert_eq!(
            badge.style().size.height,
            Some(px(BRAND_BADGE_HEIGHT).into())
        );
        assert_eq!(badge.style().overflow.x, Some(Overflow::Hidden));
        assert_eq!(badge.style().overflow.y, Some(Overflow::Hidden));
        let _ = badge.into_any_element();

        // `portal-shell.css:584-604`: 6px dot at (-2, -4) with 2px canvas halo -> 10px wrapper at (-4, -6).
        let mut pip = render_alert_pip(theme.brand(), &theme);
        assert_eq!(pip.style().size.width, Some(px(10.0).into()));
        assert_eq!(pip.style().size.height, Some(px(10.0).into()));
        assert_eq!(pip.style().inset.top, Some(px(-4.0).into()));
        assert_eq!(pip.style().inset.right, Some(px(-6.0).into()));
        assert_eq!(pip.style().background, Some(theme.canvas().into()));
        let _ = pip.into_any_element();
    }
}

#[test]
fn nav_items_use_pointer_cursor_and_token_tooltip_surface() {
    use gpui::CursorStyle;

    let handler = noop_action_handler();
    let state = ShellState {
        update_phase: Some(UpdatePhase::Available),
        ..ShellState::default()
    };
    for theme in [Theme::dark(), Theme::light()] {
        for collapsed in [true, false] {
            for item in top_nav_items(&state)
                .into_iter()
                .chain(bottom_nav_items(&state))
            {
                let mut tip = nav_tooltip_surface(item.label, &theme);
                assert_eq!(tip.style().background, Some(theme.floating().into()));
                assert_eq!(tip.style().border_color, Some(theme.border_floating()));
                assert_eq!(
                    tip.style().text.font_family.as_deref(),
                    Some(wings_ui::theme::FONT_BODY)
                );
                assert_eq!(tip.style().text.font_weight, Some(Theme::weight_regular()));
                let _ = tip.into_any_element();

                let look = RailLook::new(f32::from(u8::from(!collapsed)), (40.0, 8.0), false);
                let row = item_row(&item, &state);
                let mut btn = crate::rail_row::render_row(row, look, &theme, &handler);
                assert_eq!(btn.style().mouse_cursor, Some(CursorStyle::PointingHand));
                let _ = btn.into_any_element();
            }
        }
    }
}

#[test]
fn notifications_item_stays_visible_with_stable_id_and_unread_state() {
    let mut state = ShellState {
        show_inbox: false,
        update_phase: None,
        unread_notifications: 0,
        ..ShellState::default()
    };
    let (b, t) = (&bottom_nav_items(&state)[0], &Theme::dark());
    assert_eq!(b.destination, NavDestination::Notifications);
    assert_eq!(
        (b.destination.id(), b.label),
        ("notifications", "Notifications")
    );
    assert!(b.icon == Icon::Bell && !b.active && !b.news_dot && b.unread_count == 0);
    state.notifications_open = true;
    let ob = bottom_nav_items(&state);
    assert!(ob[0].active);
    let look = RailLook::new(1.0, (40.0, 8.0), false);
    let row = item_row(&ob[0], &state);
    let mut open_row = crate::rail_row::render_row(row, look, t, &noop_action_handler());
    assert_eq!(
        open_row.style().text.font_weight,
        Some(Theme::weight_semibold())
    );
    state.notifications_open = false;
    (state.active_nav, state.unread_notifications) = (NavDestination::Notifications, 4);
    let ab = &bottom_nav_items(&state)[0];
    assert!(ab.active && ab.news_dot && ab.unread_count == 4);
}

#[test]
fn brand_wordmark_uses_tracked_display_text_without_per_char_flex_row() {
    let t = letter_spacing_px::PORTAL_TRACKING_DISPLAY;
    assert_eq!(t, -1.0);
    let theme = Theme::dark();
    let mut wm = render_brand_wordmark(&theme);
    let ws = wm.style();
    assert_eq!((ws.display, ws.flex_direction), (None, None));
    assert_eq!(ws.text.line_height, Some(px(32.0).into()));
    assert_eq!(ws.text.font_weight, Some(Theme::weight_display()));
    assert_eq!(ws.text.color, Some(theme.nav_brand_ink()));
    let _ = wm.into_any_element();
    let len = RAIL_BRAND_WORDMARK.chars().count();
    assert_eq!(len, 12);
    assert_eq!(
        TrackedDisplayText::new(RAIL_BRAND_WORDMARK, t).tracking_px(),
        -1.0
    );
    assert_eq!(
        wings_ui::tracked_text::tracked_line_width(120.0, len, t),
        109.0
    );
    for s in ["", "A", "e\u{0301}a", "café"] {
        let _ = TrackedDisplayText::new(s, t).into_any_element();
    }
    for bad in [0.0, -0.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(TrackedDisplayText::new("ab", bad).tracking_px(), 0.0);
    }
}

#[test]
fn the_chats_entry_says_that_an_agent_waits() {
    let chats = |waiting| {
        let state = ShellState {
            agents_waiting: waiting,
            ..ShellState::default()
        };
        let item = top_nav_items(&state).remove(0);
        (item.alert_dot, item.note)
    };
    assert_eq!(chats(0), (false, None));
    assert_eq!(chats(2), (true, Some("2 agents need your input".into())));
}
