use std::rc::Rc;

use super::*;
use crate::model::{
    CommandItem, NavDestination, TabItem, ToastItem, ToastTone, noop_action_handler,
};
use crate::nav_rail::{RAIL_TOP_DEFAULT, RAIL_TOP_MACOS, rail_top_inset};

#[test]
fn shell_frame_constructs_in_dark_and_light_for_macos_and_non_macos() {
    let handler = noop_action_handler();
    let mut base = ShellState {
        overview_open: true,
        active_context_label: Some("workspace".to_string()),
        command_palette_open: true,
        ..ShellState::default()
    };
    base.open_tab(TabItem::new("c1", "Active chat"));
    base.commands.push(CommandItem::new("k1", "Open Settings"));
    base.push_toast(ToastItem::new("t1", "Ready", ToastTone::Neutral));

    for theme in [Theme::dark(), Theme::light()] {
        for is_macos in [true, false] {
            for collapsed in [true, false] {
                for status_bar_open in [true, false] {
                    let state = ShellState {
                        is_macos,
                        rail_collapsed: collapsed,
                        status_bar_open,
                        ..base.clone()
                    };
                    let expected_inset = if is_macos {
                        RAIL_TOP_MACOS
                    } else {
                        RAIL_TOP_DEFAULT
                    };
                    assert_eq!(rail_top_inset(state.is_macos), expected_inset);

                    let mut root = ShellFrame::new()
                        .sidebar(div().child("sidebar"))
                        .sidebar_width(260.0)
                        .overview(div().child("overview"))
                        .overview_width(320.0)
                        .build(&state, div().child("main"), &theme, &handler);

                    assert_eq!(root.style().background, Some(theme.canvas().into()));
                    assert_eq!(
                        root.style().text.font_family.as_deref(),
                        Some(wings_ui::theme::FONT_BODY)
                    );
                    let _ = root.into_any_element();
                }
            }
        }
    }
    assert_eq!(
        (DEFAULT_SIDEBAR_WIDTH, DEFAULT_OVERVIEW_WIDTH),
        (340.0, 380.0)
    );
    assert_eq!(DEFAULT_OVERVIEW_WIDTH, spacing::PORTAL_TOOL_PANEL_WIDTH);
    assert_eq!(radius::PORTAL_RADIUS_FRAME, 15.0);
    assert_eq!(spacing::PORTAL_WORKSPACE_INSET_TOP, 6.0);
    assert_eq!(spacing::PORTAL_WORKSPACE_INSET_END, 6.0);
}

#[test]
fn shell_frame_hides_tab_bar_on_secondary_routes() {
    let mut s = ShellState::default();
    assert!(should_show_tab_bar(&s));
    s.select_nav(NavDestination::Settings);
    assert!(!should_show_tab_bar(&s));
    s.select_nav(NavDestination::Market);
    assert!(!should_show_tab_bar(&s));
    s.select_nav(NavDestination::Chats);
    assert!(should_show_tab_bar(&s));
    s.show_tab_bar = false;
    assert!(!should_show_tab_bar(&s));
}

#[test]
fn workspace_frame_border_composites_over_canvas_not_stage() {
    let to_bytes = |color: Hsla| {
        let rgba = gpui::Rgba::from(color);
        [
            (rgba.r.clamp(0.0, 1.0) * 255.0).round() as u8,
            (rgba.g.clamp(0.0, 1.0) * 255.0).round() as u8,
            (rgba.b.clamp(0.0, 1.0) * 255.0).round() as u8,
            (rgba.a.clamp(0.0, 1.0) * 255.0).round() as u8,
        ]
    };

    let dark = Theme::dark();
    let dark_border = workspace_frame_border(&dark);
    assert_eq!(dark_border, dark.canvas().blend(dark.border_hairline()));
    assert_eq!(to_bytes(dark_border), [30, 30, 34, 255]);

    let light = Theme::light();
    let light_border = workspace_frame_border(&light);
    assert_eq!(light_border, light.canvas().blend(light.border_hairline()));
    assert_eq!(to_bytes(light_border), [220, 220, 220, 255]);
}

#[test]
fn pane_sash_geometry_matches_trailing_subpixel_seam_across_dpr() {
    let divider = Theme::dark().border_divider();
    let (off_1x, w_1x, col_1x) = pane_sash_geometry(divider, 1.0);
    assert_eq!((off_1x, w_1x), (0.0, 2.0));
    assert!((col_1x.a - divider.a * 0.5).abs() < 1e-6);

    let (off_2x, w_2x, col_2x) = pane_sash_geometry(divider, 2.0);
    assert_eq!((off_2x, w_2x), (0.5, 1.0));
    assert_eq!(col_2x, divider);
}

#[test]
fn custom_pane_widths_and_resize_sashes_mount_only_on_native_routes() {
    let handler = noop_action_handler();
    let default_state = ShellState::default();
    assert_eq!(
        ShellFrame::new().resolved_pane_widths(&default_state),
        (DEFAULT_SIDEBAR_WIDTH, DEFAULT_OVERVIEW_WIDTH)
    );

    let state = ShellState {
        sidebar_open: true,
        sidebar_width: 400.0,
        overview_open: true,
        overview_width: 450.0,
        ..default_state.clone()
    };
    assert_eq!(
        ShellFrame::new().resolved_pane_widths(&state),
        (400.0, 450.0)
    );

    let (sb_e, ov_e) = (SashEdge::Sidebar, SashEdge::Overview);
    let panes = PaneBudget {
        rail_w: state.rail_width(),
        has_sidebar: true,
        sidebar_w: state.sidebar_width,
        has_overview: true,
        overview_w: state.overview_width,
    };
    let sash = |e, s: &ShellState, has, t: &Theme| pane_resize_sash(e, panes, s, has, t, &handler);
    for theme in [Theme::dark(), Theme::light()] {
        let sb_s = sash(sb_e, &state, true, &theme).expect("sidebar sash");
        let ov_s = sash(ov_e, &state, true, &theme).expect("overview sash");
        let mut sb_el = render_sidebar_slot(div().into_any_element(), 400.0);
        assert_eq!(sb_el.style().size.width, Some(px(400.0).into()));
        let mut ov_el = render_overview_slot(
            div().into_any_element(),
            450.0,
            theme.border_divider(),
            Some(ov_s),
        );
        assert_eq!(ov_el.style().size.width, Some(px(450.0).into()));
        drop((ov_el, sb_s, sb_el));
        let m_sash = |edge: SashEdge| {
            let b = Rc::strong_count(&handler);
            let s = pane_resize_sash(edge, panes, &state, true, &theme, &handler).unwrap();
            Rc::strong_count(&handler) - b + {
                drop(s);
                0
            }
        };
        let (sb_c, ov_c) = (m_sash(sb_e), m_sash(ov_e));
        assert!(sb_c > 0 && ov_c > 0);
        let fc = |frame: ShellFrame, snap: &ShellState| {
            let b = Rc::strong_count(&handler);
            let built = frame.build(snap, div().child("main"), &theme, &handler);
            Rc::strong_count(&handler) - b + {
                drop(built);
                0
            }
        };
        let base_c = fc(ShellFrame::new(), &state);
        // The chat list also opens a menu on its empty space.
        let list_c = sb_c + 1;
        assert_eq!(
            fc(ShellFrame::new().sidebar(div()), &state) - base_c,
            list_c
        );
        assert_eq!(fc(ShellFrame::new().overview(div()), &state) - base_c, ov_c);
        assert_eq!(
            fc(ShellFrame::new().sidebar(div()).overview(div()), &state) - base_c,
            list_c + ov_c
        );
        for dest in NavDestination::ALL
            .iter()
            .copied()
            .filter(|d| !d.is_native())
        {
            let sec = ShellState {
                active_nav: dest,
                ..state.clone()
            };
            assert!(sash(sb_e, &sec, true, &theme).is_none());
            assert!(sash(ov_e, &sec, true, &theme).is_none());
            let sb = fc(ShellFrame::new(), &sec);
            assert_eq!(
                fc(ShellFrame::new().sidebar(div()).overview(div()), &sec),
                sb,
                "{dest:?}"
            );
        }
    }
    let dark = Theme::dark();
    let closed = ShellState {
        sidebar_open: false,
        overview_open: false,
        ..state.clone()
    };
    assert!(sash(sb_e, &closed, true, &dark).is_none());
    assert!(sash(ov_e, &closed, true, &dark).is_none());
    assert!(sash(sb_e, &state, false, &dark).is_none());
    assert!(sash(ov_e, &state, false, &dark).is_none());
    for (sw, ow, want) in [
        (100.0, 100.0, (240.0, 300.0)),
        (900.0, 900.0, (480.0, 560.0)),
        (f32::NAN, f32::INFINITY, (340.0, 380.0)),
    ] {
        let s = ShellState {
            sidebar_width: sw,
            overview_width: ow,
            ..state.clone()
        };
        assert_eq!(ShellFrame::new().resolved_pane_widths(&s), want);
    }
    assert_eq!(
        ShellFrame::new()
            .sidebar_width(260.0)
            .overview_width(320.0)
            .resolved_pane_widths(&state),
        (260.0, 320.0)
    );
    assert_eq!(
        ShellFrame::new()
            .sidebar_width(50.0)
            .overview_width(999.0)
            .resolved_pane_widths(&state),
        (240.0, 560.0)
    );
}

#[test]
fn landing_stage_background_and_centering_threshold_match_spec() {
    let (light, dark, bg) = (Theme::light(), Theme::dark(), center_slot_background);
    assert!(!ShellFrame::new().landing && ShellFrame::new().landing(true).landing);
    assert_eq!(
        ShellFrame::new()
            .toast_floor_height(178.0)
            .toast_floor_height,
        Some(178.0)
    );
    assert_eq!(
        (bg(false, &light), bg(true, &light)),
        (light.stage(), light.stage_landing())
    );
    assert_ne!(bg(false, &light), bg(true, &light));
    assert_eq!(bg(true, &dark), dark.stage());
    for t in [
        Theme::noir_dark(),
        Theme::noir_light(),
        Theme::mono_dark(),
        Theme::mono_light(),
    ] {
        assert_eq!(bg(true, &t), t.canvas().blend(t.stage_veil()));
    }
    let open_bar = ShellState::default();
    assert_eq!(stage_chrome_height(&open_bar), 96.0);
    assert!(can_center_landing(900.0, &open_bar) && can_center_landing(800.0, &open_bar));
    assert!(can_center_landing(640.0, &open_bar) && !can_center_landing(639.0, &open_bar));
    let closed_bar = ShellState {
        status_bar_open: false,
        ..open_bar
    };
    assert_eq!(stage_chrome_height(&closed_bar), 62.0);
    assert!(can_center_landing(606.0, &closed_bar) && !can_center_landing(605.0, &closed_bar));
    let mut stage = render_landing_stage(div(), div(), light.stage_landing());
    let st = stage.style();
    assert_eq!(st.background, Some(light.stage_landing().into()));
    assert_eq!(
        st.padding.bottom,
        Some(px(LANDING_CENTER_BOTTOM_PAD).into())
    );
    assert_eq!(
        st.padding.left,
        Some(px(spacing::PORTAL_COLUMN_CONVERSATION_GUTTER).into())
    );
    assert_eq!(TOP_DRAG_STRIP_HEIGHT, 7.0);
    const { assert!(TOP_DRAG_STRIP_PRIORITY < crate::sash::SASH_LAYER_PRIORITY) };
    let mut strip = build_top_drag_strip();
    let ss = strip.style();
    assert_eq!(ss.size.height, Some(px(TOP_DRAG_STRIP_HEIGHT).into()));
    assert!(ss.background.is_none() && ss.border_widths.top.is_none());
}

#[test]
fn budgeted_pane_widths_preserve_center_and_keep_narrow_chat_identical() {
    let (bw, c) = (budgeted_pane_widths, FRAME_HORIZONTAL_CHROME);
    let mk = |rc, hs, sw, ho, ow| PaneBudget {
        rail_w: crate::nav_rail::rail_width(rc),
        has_sidebar: hs,
        sidebar_w: sw,
        has_overview: ho,
        overview_w: ow,
    };
    let def = mk(false, true, 340.0, true, 380.0);
    assert_eq!(
        (bw(1440.0, def), bw(1200.0, def)),
        ((340.0, 380.0), (340.0, 380.0))
    );
    let (s1280, o1280) = bw(1280.0, mk(false, true, 480.0, true, 560.0));
    assert_eq!((s1280, o1280), (384.0, 448.0));
    assert!(1280.0 - 200.0 - c - s1280 - o1280 >= MIN_CENTER_WIDTH);
    for (rc, rw) in [(false, 200.0), (true, 80.0)] {
        let (sw, ow) = bw(720.0, mk(rc, true, 340.0, true, 380.0));
        assert!(sw < 340.0 && ow < 380.0 && sw > 0.0 && ow > 0.0);
        assert!(720.0 - rw - c - sw - ow >= MIN_CENTER_WIDTH);
    }
    assert_eq!(
        bw(720.0, mk(false, true, 340.0, false, 380.0)),
        (272.0, 0.0)
    );
    assert_eq!(bw(720.0, mk(true, true, 340.0, false, 380.0)), (340.0, 0.0));
    assert_eq!(
        (bw(300.0, def), bw(f32::NAN, def)),
        ((0.0, 0.0), (340.0, 380.0))
    );
}

#[test]
fn right_pane_clamps_width_and_is_mutually_exclusive_with_overview() {
    assert_eq!(MIN_RIGHT_PANE_WIDTH, 352.0);
    assert!((420.0..=480.0).contains(&DEFAULT_RIGHT_PANE_WIDTH));
    assert_eq!(clamp_right_pane_width(0.0), 352.0);
    assert_eq!(clamp_right_pane_width(-50.0), 352.0);
    assert_eq!(clamp_right_pane_width(351.9), 352.0);
    assert_eq!(clamp_right_pane_width(352.0), 352.0);
    assert_eq!(clamp_right_pane_width(460.0), 460.0);
    assert_eq!(clamp_right_pane_width(640.0), 640.0);
    assert_eq!(clamp_right_pane_width(2_000.0), MAX_RIGHT_PANE_WIDTH);
    assert_eq!(clamp_right_pane_width(f32::NAN), DEFAULT_RIGHT_PANE_WIDTH);
    assert_eq!(
        clamp_right_pane_width(f32::INFINITY),
        DEFAULT_RIGHT_PANE_WIDTH
    );
    assert_eq!(
        ShellFrame::new()
            .right_pane(div(), None)
            .resolved_right_pane_width(),
        DEFAULT_RIGHT_PANE_WIDTH
    );
    assert_eq!(
        ShellFrame::new()
            .right_pane(div(), Some(120.0))
            .resolved_right_pane_width(),
        352.0
    );

    let wide_panes = PaneBudget {
        rail_w: 200.0,
        has_sidebar: false,
        sidebar_w: 0.0,
        has_overview: true,
        overview_w: 640.0,
    };
    assert_eq!(budgeted_slot_widths(1440.0, wide_panes, true), (0.0, 640.0));
    assert_eq!(
        budgeted_slot_widths(1440.0, wide_panes, false),
        (0.0, 560.0)
    );
    let (_, narrow_rp) = budgeted_slot_widths(700.0, wide_panes, true);
    assert!(700.0 - 200.0 - FRAME_HORIZONTAL_CHROME - narrow_rp >= MIN_CENTER_WIDTH);

    let theme = Theme::dark();
    let mut slot_el = render_right_pane_slot(
        div().into_any_element(),
        clamp_right_pane_width(200.0),
        theme.border_divider(),
    );
    assert_eq!(slot_el.style().size.width, Some(px(352.0).into()));

    let open_state = ShellState {
        overview_open: true,
        ..ShellState::default()
    };
    // Both builder orderings pick right_pane over overview and clamp width >= 352px.
    assert!(matches!(
        ShellFrame::new()
            .overview(div())
            .right_pane(div(), Some(200.0))
            .take_right_slot(&open_state),
        ActiveRightSlot::RightPane(_, w) if w == 352.0
    ));
    assert!(matches!(
        ShellFrame::new()
            .right_pane(div(), None)
            .overview(div())
            .take_right_slot(&open_state),
        ActiveRightSlot::RightPane(_, w) if w == DEFAULT_RIGHT_PANE_WIDTH
    ));
    assert!(matches!(
        ShellFrame::new()
            .overview(div())
            .take_right_slot(&open_state),
        ActiveRightSlot::Overview(_, w) if w == DEFAULT_OVERVIEW_WIDTH
    ));

    // right_pane mounts even when state.overview_open is false; overview does not.
    let closed_overview = ShellState {
        overview_open: false,
        ..ShellState::default()
    };
    assert!(matches!(
        ShellFrame::new()
            .overview(div())
            .right_pane(div(), Some(400.0))
            .take_right_slot(&closed_overview),
        ActiveRightSlot::RightPane(_, w) if w == 400.0
    ));
    assert!(matches!(
        ShellFrame::new()
            .overview(div())
            .take_right_slot(&closed_overview),
        ActiveRightSlot::None
    ));

    // Secondary (non-native) routes mount neither overview nor right_pane.
    let secondary = ShellState {
        active_nav: NavDestination::Settings,
        overview_open: true,
        ..ShellState::default()
    };
    assert!(matches!(
        ShellFrame::new()
            .overview(div())
            .right_pane(div(), Some(460.0))
            .take_right_slot(&secondary),
        ActiveRightSlot::None
    ));

    // Building with right_pane suppresses the overview resize sash handler in both themes.
    let handler = noop_action_handler();
    for t in [Theme::dark(), Theme::light()] {
        let count_handlers = |frame: ShellFrame| {
            let before = Rc::strong_count(&handler);
            let built = frame.build(&open_state, div(), &t, &handler);
            let delta = Rc::strong_count(&handler) - before;
            drop(built);
            delta
        };
        let base_c = count_handlers(ShellFrame::new());
        let ov_c = count_handlers(ShellFrame::new().overview(div()));
        let rp_c = count_handlers(
            ShellFrame::new()
                .overview(div())
                .right_pane(div(), Some(480.0)),
        );
        assert!(ov_c > base_c);
        assert_eq!(rp_c, base_c);
    }

    // Toast insets honor custom right-pane width beyond MAX_OVERVIEW_WIDTH.
    let (ov_right, _) = toast_insets_for_viewport(1440.0, false, None, wide_panes);
    let (rp_right, _) = toast_insets_for_slot(1440.0, false, None, wide_panes, true);
    assert_eq!(rp_right - ov_right, 80.0);
}

#[gpui::test]
fn mask_frame_corners_paints_spandrels_after_child_and_before_border(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::{Context, Render, VisualTestContext};
    use wings_ui::backdrop::corners::CornerSet;
    use wings_ui::{Backdrop, Frost, Glass, GlassScope, WindowLook};

    struct Host {
        state: ShellState,
        theme: Theme,
        corners: CornerSet,
        marker: Hsla,
    }
    impl Render for Host {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let handler = noop_action_handler();
            let marker = self.marker;
            let body = div().size_full().child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| window.paint_quad(fill(bounds, marker)),
                )
                .size_full(),
            );
            let mut sf = ShellFrame::new();
            if self.state.sidebar_open {
                sf = sf.sidebar(div().size_full());
            }
            sf.mask_frame_corners(self.corners)
                .build(&self.state, body, &self.theme, &handler)
        }
    }

    let marker = gpui::Hsla {
        h: 0.33,
        s: 0.9,
        l: 0.5,
        a: 1.0,
    };
    let sidebar_glass = Theme::dark().with_backdrop(Backdrop {
        artwork: None,
        dark: WindowLook {
            glass: Some(Glass {
                tint: 29,
                scope: GlassScope::Sidebar,
                frost: Frost::Titlebar,
            }),
            fade: 0,
        },
        light: WindowLook::SOLID,
    });
    let window_glass = Theme::dark().with_backdrop(Backdrop {
        artwork: None,
        dark: WindowLook {
            glass: Some(Glass {
                tint: 40,
                scope: GlassScope::Window,
                frost: Frost::UnderWindow,
            }),
            fade: 0,
        },
        light: WindowLook::SOLID,
    });

    for (label, theme, expected_color, nav, corners, flipped, scale) in [
        (
            "solid-dark-2x",
            Theme::dark(),
            Theme::dark().canvas(),
            NavDestination::Settings,
            CornerSet::ALL,
            false,
            2.0,
        ),
        (
            "solid-light-1x",
            Theme::light(),
            Theme::light().canvas(),
            NavDestination::Settings,
            CornerSet::ALL,
            false,
            1.0,
        ),
        (
            "sidebar-glass-secondary",
            sidebar_glass,
            Theme::dark().canvas(),
            NavDestination::Settings,
            CornerSet::ALL,
            false,
            2.0,
        ),
        (
            "window-glass-secondary",
            window_glass,
            Theme::dark().canvas().opacity(0.60),
            NavDestination::Settings,
            CornerSet::ALL,
            false,
            2.0,
        ),
        (
            "sidebar-glass-flipped-tool",
            sidebar_glass,
            Theme::dark().canvas().opacity(0.71),
            NavDestination::Chats,
            CornerSet::BOTTOM_LEFT,
            true,
            2.0,
        ),
    ] {
        let mut state = ShellState {
            is_macos: true,
            active_nav: nav,
            sidebar_open: nav.is_native(),
            status_bar_open: true,
            ..ShellState::default()
        };
        state.panes_flipped = flipped;
        let win = cx.add_window(|_, _| Host {
            state: state.clone(),
            theme,
            corners: CornerSet::NONE,
            marker,
        });
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        vcx.simulate_scale_factor_change(scale);
        vcx.simulate_resize(size(gpui::px(1440.0), gpui::px(900.0)));
        vcx.run_until_parked();
        let base_count = vcx.update(|w, _| w.painted_quads().len());

        win.update(&mut vcx, |h, _, cx| {
            h.corners = corners;
            cx.notify();
        })
        .unwrap();
        vcx.run_until_parked();
        vcx.update(|w, _| {
            let quads = w.painted_quads();
            let marker_key = quads
                .iter()
                .enumerate()
                .filter(|(_, q)| q.background.as_solid() == Some(marker))
                .map(|(i, q)| (q.order, i))
                .max()
                .expect("child marker quad");
            let border_color = workspace_frame_border(&theme);
            let border_key = quads
                .iter()
                .enumerate()
                .filter(|(_, q)| {
                    q.border_color == border_color
                        && (q.border_widths.left.0 - scale).abs() <= 0.5
                        && (q.corner_radii.top_left.0 - radius::PORTAL_RADIUS_FRAME * scale).abs()
                            <= 0.5
                })
                .map(|(i, q)| (q.order, i))
                .min()
                .expect("workspace frame 1pt border quad");
            let spandrels: Vec<_> = quads
                .iter()
                .enumerate()
                .filter(|(_, q)| {
                    q.border_color == expected_color
                        && q.background.is_transparent()
                        && q.border_widths.left.0 >= 14.0 * scale
                        && !q.content_mask.bounds.is_empty()
                })
                .collect();
            assert!(!spandrels.is_empty(), "{label}: expected spandrel quads");
            assert!(quads.len() > base_count, "{label}: expected added quads");
            for (i, q) in &spandrels {
                assert!(
                    (q.order, *i) > marker_key,
                    "{label}: spandrel must paint after child"
                );
                assert!(
                    (q.order, *i) < border_key,
                    "{label}: spandrel must paint before 1pt border"
                );
                assert!(q.content_mask.bounds.size.width.0 <= 16.0 * scale + 0.5);
                assert!(q.content_mask.bounds.size.height.0 <= 16.0 * scale + 0.5);
            }
        });
    }

    // Unframed compact native window omits spandrel quads completely even when requested.
    let mut narrow = ShellState {
        is_macos: true,
        active_nav: NavDestination::Chats,
        ..ShellState::default()
    };
    narrow.narrow.width = crate::narrow::WidthClass::Compact;
    assert!(!narrow.rail_docks());
    let win = cx.add_window(|_, _| Host {
        state: narrow.clone(),
        theme: Theme::dark(),
        corners: CornerSet::NONE,
        marker,
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.simulate_resize(size(gpui::px(480.0), gpui::px(800.0)));
    vcx.run_until_parked();
    let base_narrow = vcx.update(|w, _| w.painted_quads().len());
    win.update(&mut vcx, |h, _, cx| {
        h.corners = CornerSet::ALL;
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    assert_eq!(vcx.update(|w, _| w.painted_quads().len()), base_narrow);
}
