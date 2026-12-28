//! Unit tests for [`crate::view`] composer rendering and token parity.

use super::*;
use crate::menus::{
    MenuAnchor, render_effort_menu, render_effort_menu_anchored, render_model_menu,
    render_model_menu_anchored, render_more_menu, render_more_menu_anchored,
};
use crate::model::{AttachmentChip, ComposerMenu, EffortLevel, EffortOption, ModelOption};
use gpui::{Bounds, IntoElement, size};

fn rich_state() -> ComposerState {
    ComposerState {
        text: "Check @file:src/main.rs\nand @file:src/lib.rs".into(),
        focused: true,
        workspace_label: Some("home".into()),
        branch_label: Some(strings::STATUS_STACK_CODING_NO_BRANCH.into()),
        model_id: "mock/reasoning-pro".into(),
        model_display: "Mock Reasoning Pro".into(),
        effort_label: "Medium".into(),
        effort_levels: vec![EffortLevel::Low, EffortLevel::Medium, EffortLevel::High],
        selected_effort: Some(EffortLevel::Medium),
        options: vec![EffortOption::Thinking(true)],
        available_models: vec![
            ModelOption {
                id: "mock/reasoning-pro".into(),
                display_name: "Mock Reasoning Pro".into(),
                provider: "mock".into(),
                context_label: "200k".into(),
                is_selected: true,
                badge: Some("Pro".into()),
            },
            ModelOption {
                id: "custom/hermes-4".into(),
                display_name: "Hermes 4 70B".into(),
                provider: "custom".into(),
                context_label: "128k".into(),
                is_selected: false,
                badge: None,
            },
        ],
        attachments: vec![AttachmentChip {
            id: "att-1".into(),
            label: "capture.png".into(),
            is_image: true,
            size_bytes: 12_288,
            mime: "image/png".into(),
        }],
        ..ComposerState::default()
    }
}

#[test]
fn composer_renders_all_menus_and_matches_portal_border_tokens() {
    for theme in [Theme::dark(), Theme::light()] {
        for menu in [
            ComposerMenu::None,
            ComposerMenu::Effort,
            ComposerMenu::Model,
            ComposerMenu::More,
        ] {
            let mut state = rich_state();
            state.open_menu = menu;
            let mut root = render_composer(&state, &theme, |_, _, _| {});
            assert_eq!(root.style().background, Some(theme.composer_fill().into()));
            assert_eq!(root.style().border_widths.top, Some(px(1.0).into()));
            assert_eq!(root.style().border_color, Some(theme.border_field()));
            let _ = root.into_any_element();
        }

        let idle = ComposerState::default();
        let mut idle_root = render_composer(&idle, &theme, |_, _, _| {});
        let expected_idle = if theme.is_dark() {
            theme.border_hairline()
        } else {
            theme.border_control()
        };
        assert_eq!(idle_root.style().border_color, Some(expected_idle));
        assert_eq!(idle_root.style().max_size.width, Some(px(960.0).into()));
        let _ = idle_root.into_any_element();

        // Gradient stops carry full alpha before `.opacity(alpha)` scales once (no double-alpha).
        for stop in theme.composer_gradient_stops() {
            assert_eq!(stop.a, 1.0);
        }
    }
    assert_eq!(COMPOSER_MAX_WIDTH_PX, 960.0);
    assert_eq!(COMPOSER_EDGE_MID_STOP, 0.84135);
}

#[test]
fn composer_handles_empty_busy_dragging_transcribing_and_input_slot() {
    let dark = Theme::dark();
    let bounds = TriggerBounds::new();
    bounds.record(
        ComposerMenu::Model,
        Bounds::new(point(px(400.0), px(760.0)), size(px(120.0), px(32.0))),
    );
    let mut state = rich_state();
    let _ = render_composer_with_input(
        &state,
        Some(div().into_any_element()),
        bounds.anchors(),
        &dark,
        |_, _, _| {},
    )
    .into_any_element();
    let _ = render_composer_with_bounds(
        &state,
        Some(div().into_any_element()),
        &bounds,
        &Theme::light(),
        |_, _, _| {},
    )
    .into_any_element();

    bounds.clear();
    assert_eq!(bounds.anchors(), ComposerAnchors::default());

    state.busy = true;
    state.voice_active = true;
    let _ = render_composer(&state, &dark, |_, _, _| {}).into_any_element();

    state.dragging = true;
    let mut drag_root = render_composer(&state, &dark, |_, _, _| {});
    assert_eq!(drag_root.style().border_color, Some(dark.focus_ring()));
    let _ = drag_root.into_any_element();

    state.dragging = false;
    state.transcribing = true;
    let _ = render_composer(&state, &Theme::light(), |_, _, _| {}).into_any_element();
}

#[test]
fn anchored_and_standalone_popovers_and_chip_tones_build() {
    let theme = Theme::dark();
    let mut state = rich_state();
    state.model_filter = "mock".into();
    let bounds = Bounds::new(point(px(640.0), px(780.0)), size(px(96.0), px(32.0)));

    let _ = render_effort_menu(&state, &theme, |_, _, _| {}).into_any_element();
    let _ = render_effort_menu_anchored(&state, MenuAnchor::Bounds(bounds), &theme, |_, _, _| {})
        .into_any_element();
    let _ = render_model_menu(&state, &theme, |_, _, _| {}).into_any_element();
    let _ = render_model_menu_anchored(
        &state,
        MenuAnchor::Point(point(px(500.0), px(780.0))),
        &theme,
        |_, _, _| {},
    )
    .into_any_element();
    let _ = render_more_menu(&state, &theme, |_, _, _| {}).into_any_element();
    let _ = render_more_menu_anchored(&state, MenuAnchor::Bounds(bounds), &theme, |_, _, _| {})
        .into_any_element();

    state.options.clear();
    let _ = render_effort_menu(&state, &Theme::light(), |_, _, _| {}).into_any_element();
    state.model_filter = "no-such-model".into();
    let _ = render_model_menu(&state, &Theme::light(), |_, _, _| {}).into_any_element();

    for tone in [
        ChipTone::File,
        ChipTone::Folder,
        ChipTone::Url,
        ChipTone::Image,
        ChipTone::Tool,
        ChipTone::Git,
        ChipTone::Terminal,
        ChipTone::Session,
        ChipTone::Command,
    ] {
        let (fg, bg) = chip_tone_colors(tone, &theme);
        assert!(bg.a < fg.a || fg.a == 0.0);
    }
}

#[test]
fn composer_renders_cleanly_in_noir_and_mono_preserving_spectrum_edge() {
    use gpui::Rgba;
    use wings_ui::ThemeSkin;

    let portal_dark = Theme::dark();
    let state = rich_state();
    for skin in [ThemeSkin::Noir, ThemeSkin::Mono] {
        for base in [Theme::dark(), Theme::light()] {
            let theme = base.with_skin(skin);
            let mut root = render_composer(&state, &theme, |_, _, _| {});
            assert_eq!(root.style().background, Some(theme.composer_fill().into()));
            let rgb = Rgba::from(theme.composer_fill());
            assert!((rgb.r - rgb.b).abs() <= 0.02);
            if theme.is_dark() {
                assert_ne!(theme.composer_fill(), portal_dark.composer_fill());
                assert_ne!(
                    theme.token_color("portal-raw-ink-90", colors::PORTAL_RAW_INK_90),
                    portal_dark.color(colors::PORTAL_RAW_INK_90)
                );
            }
            let stops = theme.composer_gradient_stops();
            assert_eq!(stops[0], theme.brand());
            assert_eq!(stops[1], theme.color(colors::PORTAL_SPECTRUM_RED));
            assert_eq!(stops[2], theme.color(colors::PORTAL_SPECTRUM_YELLOW));
            let _ = root.into_any_element();
        }
    }
}

#[test]
fn composer_edge_samples_linearly_in_srgb_and_menu_width_matches_portal() {
    let theme = Theme::dark();
    let stops = theme.composer_gradient_stops();
    let r0 = Rgba::from(stops[0]);
    let r1 = Rgba::from(stops[1]);
    let mid = Rgba::from(sample_composer_edge_srgb(
        stops,
        COMPOSER_EDGE_MID_STOP * 0.5,
        0.8,
    ));
    assert!((mid.r - (r0.r + r1.r) * 0.5).abs() < 0.01);
    assert!((mid.g - (r0.g + r1.g) * 0.5).abs() < 0.01);
    assert!((mid.b - (r0.b + r1.b) * 0.5).abs() < 0.01);
    assert!((mid.a - 0.8).abs() < 1e-6);

    let at_stop = Rgba::from(sample_composer_edge_srgb(
        stops,
        COMPOSER_EDGE_MID_STOP,
        0.4,
    ));
    assert!((at_stop.r - r1.r).abs() < 0.01);
    assert!((at_stop.b - r1.b).abs() < 0.01);
    assert!((at_stop.a - 0.4).abs() < 1e-6);
    assert_eq!(crate::menus::MODEL_MENU_WIDTH, 416.0);
}

#[test]
fn voice_click_cancels_while_transcribing() {
    use gpui::CursorStyle;

    for theme in [Theme::dark(), Theme::light()] {
        let idle = ComposerState::default();
        let handler: ActionHandler = Rc::new(|_, _, _| {});
        assert_eq!(Rc::strong_count(&handler), 1);

        let mut idle_btn = render_voice_button(&idle, &theme, &handler);
        assert_eq!(Rc::strong_count(&handler), 2);
        assert_eq!(
            idle_btn.style().mouse_cursor,
            Some(CursorStyle::PointingHand)
        );
        assert_eq!(idle_btn.style().opacity, None);
        assert_eq!(
            idle_btn.style().background,
            Some(theme.transparent().into())
        );
        // Room for the focus ring, unseen until then.
        assert_eq!(idle_btn.style().border_widths.top, Some(px(1.0).into()));
        assert_eq!(idle_btn.style().border_color, Some(theme.transparent()));
        drop(idle_btn);
        assert_eq!(Rc::strong_count(&handler), 1);

        let active = ComposerState {
            voice_active: true,
            ..ComposerState::default()
        };
        let mut active_btn = render_voice_button(&active, &theme, &handler);
        assert_eq!(Rc::strong_count(&handler), 2);
        assert_eq!(
            active_btn.style().mouse_cursor,
            Some(CursorStyle::PointingHand)
        );
        assert_eq!(active_btn.style().opacity, None);
        assert_eq!(
            active_btn.style().background,
            Some(theme.control_toggled().into())
        );
        assert_eq!(active_btn.style().border_widths.top, Some(px(1.0).into()));
        assert_eq!(
            active_btn.style().border_color,
            Some(theme.text_brand().opacity(0.5))
        );
        drop(active_btn);

        for stale_active in [false, true] {
            let mut transcribing = ComposerState {
                voice_active: stale_active,
                transcribing: true,
                ..ComposerState::default()
            };
            let mut btn = render_voice_button(&transcribing, &theme, &handler);
            assert_eq!(Rc::strong_count(&handler), 2);
            assert_eq!(btn.style().mouse_cursor, Some(CursorStyle::PointingHand));
            assert_eq!(btn.style().opacity, Some(theme.opacity_disabled()));
            assert_eq!(btn.style().background, Some(theme.transparent().into()));
            assert_eq!(btn.style().border_color, Some(theme.transparent()));

            // Verify opening `More` while transcribing attaches dismiss + 4 rows (no ToggleVoice).
            let more_handler: ActionHandler = Rc::new(|_, _, _| {});
            let more_surface =
                crate::more_menu::build_more_menu_surface(&transcribing, &theme, &more_handler);
            assert_eq!(Rc::strong_count(&more_handler), 6);

            assert!(transcribing.apply_action(ComposerAction::ToggleVoice));
            assert!(!transcribing.transcribing && !transcribing.voice_active);
            drop(btn);
            assert_eq!(Rc::strong_count(&handler), 1);
            let _ = more_surface.into_any_element();
        }
    }
}

#[test]
fn coding_row_sits_inside_surface_padding_and_more_folds_effort() {
    use crate::status_stack::CODING_ROW_MIN_HEIGHT_PX;

    let state = rich_state();
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    for theme in [Theme::dark(), Theme::light()] {
        let mut inner = build_composer_surface_inner(&state, div(), true, &theme, &handler);
        assert_eq!(
            inner.style().padding.top,
            Some(px(COMPOSER_SURFACE_PAD_PX).into())
        );
        assert_eq!(
            inner.style().padding.left,
            Some(px(COMPOSER_SURFACE_PAD_PX).into())
        );
        assert_eq!(
            inner.style().padding.right,
            Some(px(COMPOSER_SURFACE_PAD_PX).into())
        );
        assert_eq!(
            inner.style().padding.bottom,
            Some(px(COMPOSER_SURFACE_PAD_PX).into())
        );
        let _ = inner.into_any_element();

        let mut header = render_context_header(&state, &theme, &handler);
        assert_eq!(
            header.style().min_size.height,
            Some(px(CODING_ROW_MIN_HEIGHT_PX).into())
        );
        assert_eq!(header.style().padding.top, Some(px(6.0).into()));
        assert_eq!(header.style().padding.left, Some(px(14.0).into()));
        assert_eq!(header.style().border_widths.bottom, Some(px(1.0).into()));
        let _ = header.into_any_element();

        // Resting toolbar (wide, effort, More closed): model + effort + voice + voice_toggle + send = 5 (+1).
        let closed_handler: ActionHandler = Rc::new(|_, _, _| {});
        let _ = render_tools(
            &state,
            ComposerAnchors::default(),
            None,
            ComposerWidthTier::Wide,
            &theme,
            &closed_handler,
        )
        .into_any_element();
        assert_eq!(Rc::strong_count(&closed_handler), 6);

        // With More open: model + voice + more_btn + 6 menu handlers + send = 10 (+1).
        let mut open = state.clone();
        open.open_menu = ComposerMenu::More;
        let open_handler: ActionHandler = Rc::new(|_, _, _| {});
        let _ = render_tools(
            &open,
            ComposerAnchors::default(),
            None,
            ComposerWidthTier::Wide,
            &theme,
            &open_handler,
        )
        .into_any_element();
        assert_eq!(Rc::strong_count(&open_handler), 11);

        // Narrow (<= 520px) with More closed: effort folds away, More button mounts (no menu yet)
        // -> model + voice + more_btn + send = 4 clones (+1).
        let narrow_handler: ActionHandler = Rc::new(|_, _, _| {});
        let _ = render_tools(
            &state,
            ComposerAnchors::default(),
            None,
            ComposerWidthTier::Narrow,
            &theme,
            &narrow_handler,
        )
        .into_any_element();
        assert_eq!(Rc::strong_count(&narrow_handler), 5);
    }
}

#[test]
fn model_picker_header_and_footer_render_portal_chrome() {
    use crate::menus::{
        MODEL_FILTER_BUTTON_MIN_WIDTH, MODEL_FILTER_CONTROL_HEIGHT, MODEL_FILTER_MAX_WIDTH,
        MODEL_MENU_ROW_HEIGHT, build_model_footer_row, build_model_menu_footer,
        build_model_menu_surface, model_picker::build_model_menu_header,
    };
    use gpui::CursorStyle;

    assert_eq!(MODEL_FILTER_CONTROL_HEIGHT, 40.0);
    assert_eq!(MODEL_FILTER_BUTTON_MIN_WIDTH, 96.0);
    assert_eq!(MODEL_MENU_ROW_HEIGHT, 36.0);
    assert_eq!(strings::SHELL_MODEL_MENU_SEARCH, "Search models");
    assert_eq!(strings::MESSAGING_FILTER, "Filter");
    assert_eq!(strings::SHELL_MODEL_MENU_REFRESH_MODELS, "Refresh models");
    assert_eq!(
        strings::MODEL_PICKER_ADD_CUSTOM_MODEL_ACTION,
        "Add custom model…"
    );
    assert_eq!(strings::SHELL_MODEL_MENU_EDIT_MODELS, "Edit models…");

    for theme in [Theme::dark(), Theme::light()] {
        let handler: ActionHandler = Rc::new(|_, _, _| {});
        let ink_90 = theme.token_color("portal-raw-ink-90", colors::PORTAL_RAW_INK_90);

        let mut state = rich_state();
        state.open_menu = ComposerMenu::Model;
        // Fresh handlers for composite Divs because GPUI holds child AnyElements in a
        // thread-local arena until a window draw pass drains it.
        let empty_handler: ActionHandler = Rc::new(|_, _, _| {});
        let mut header_empty = build_model_menu_header(&state, None, &theme, &empty_handler);
        assert_eq!(header_empty.style().padding.top, Some(px(8.0).into()));
        assert_eq!(header_empty.style().padding.left, Some(px(8.0).into()));
        assert_eq!(
            header_empty.style().max_size.width,
            Some(px(MODEL_FILTER_MAX_WIDTH).into())
        );
        assert_eq!(Rc::strong_count(&empty_handler), 2);

        let filtered_handler: ActionHandler = Rc::new(|_, _, _| {});
        state.model_filter = "mock".into();
        let header_filtered = build_model_menu_header(&state, None, &theme, &filtered_handler);
        assert_eq!(Rc::strong_count(&filtered_handler), 3);
        drop((header_empty, header_filtered));

        let mut refresh_row = build_model_footer_row(
            "composer-model-refresh",
            Icon::UpdatesSync,
            strings::SHELL_MODEL_MENU_REFRESH_MODELS,
            Some(ComposerAction::RefreshModels),
            &theme,
            &handler,
        );
        assert_eq!(Rc::strong_count(&handler), 2);
        assert_eq!(refresh_row.style().min_size.height, Some(px(36.0).into()));
        assert_eq!(refresh_row.style().text.color, Some(ink_90));
        assert_eq!(
            refresh_row.style().text.font_weight,
            Some(Theme::weight_medium())
        );
        assert_eq!(
            refresh_row.style().mouse_cursor,
            Some(CursorStyle::PointingHand)
        );
        drop(refresh_row);
        assert_eq!(Rc::strong_count(&handler), 1);

        let mut passive_row = build_model_footer_row(
            "composer-model-edit",
            Icon::Settings,
            strings::SHELL_MODEL_MENU_EDIT_MODELS,
            None,
            &theme,
            &handler,
        );
        assert_eq!(Rc::strong_count(&handler), 1);
        assert_eq!(passive_row.style().mouse_cursor, Some(CursorStyle::Arrow));
        assert_eq!(passive_row.style().min_size.height, Some(px(36.0).into()));
        drop(passive_row);

        let footer_handler: ActionHandler = Rc::new(|_, _, _| {});
        let footer = build_model_menu_footer(&theme, &footer_handler);
        // Refresh models, Add custom model, and Edit models attach click handlers.
        assert_eq!(Rc::strong_count(&footer_handler), 4);
        drop(footer);

        assert!(!state.apply_action(ComposerAction::RefreshModels));
        assert_eq!(state.open_menu, ComposerMenu::Model);

        let mut surface = build_model_menu_surface(&state, &theme, &handler);
        assert_eq!(surface.style().border_widths.top, Some(px(1.0).into()));
        assert_eq!(
            surface.style().border_color,
            Some(theme.border_floating_menu())
        );
        let _ = surface.into_any_element();

        state.available_models.clear();
        let _ = build_model_menu_surface(&state, &theme, &handler).into_any_element();
    }
}

#[test]
fn status_stack_tray_mounts_only_with_background_tasks_and_squares_top_corners() {
    use crate::status_stack::{
        GRIP_HIT_HEIGHT_PX, GRIP_HIT_WIDTH_PX, GRIP_PILL_HEIGHT_PX, GRIP_PILL_WIDTH_PX,
        GRIP_REST_OPACITY, GRIP_TOP_OFFSET_PX, STATUS_TRAY_HEIGHT_PX, background_count_label,
        render_status_drawer_toggle, render_status_grip_pill, render_status_tray,
        wrap_composer_with_status_stack,
    };
    use gpui::CursorStyle;

    let card_r = Some(px(radius::PORTAL_RADIUS_COMPOSER).into());
    let zero = Some(px(0.0).into());
    let one = Some(px(1.0).into());

    assert_eq!(STATUS_TRAY_HEIGHT_PX, 26.0);
    assert_eq!(GRIP_PILL_WIDTH_PX, 28.0);
    assert_eq!(GRIP_PILL_HEIGHT_PX, 3.0);
    assert_eq!(
        wings_i18n::generated::function_signature("statusStack.background"),
        Some("(count) => {count} Background")
    );
    assert_eq!(background_count_label(1), "1 Background");
    assert_eq!(background_count_label(3), "3 Background");

    let mut toggle_state = ComposerState::default();
    assert_eq!(toggle_state.background_task_count, 0);
    assert!(!toggle_state.status_stack_expanded);
    assert!(!toggle_state.show_status_grip);
    assert!(toggle_state.apply_action(ComposerAction::ToggleStatusStack));
    assert!(toggle_state.status_stack_expanded);
    assert!(toggle_state.apply_action(ComposerAction::ToggleStatusStack));
    assert!(!toggle_state.status_stack_expanded);

    for theme in [Theme::dark(), Theme::light()] {
        let handler: ActionHandler = Rc::new(|_, _, _| {});

        // Resting state (background_task_count == 0, show_status_grip == false):
        // omits tray and grip wrapper and keeps 12px rounded top and bottom corners.
        let idle = ComposerState::default();
        let mut resting = render_composer(&idle, &theme, |_, _, _| {});
        assert_eq!(
            resting.style().background,
            Some(theme.composer_fill().into())
        );
        assert_eq!(resting.style().corner_radii.top_left, card_r);
        assert_eq!(resting.style().corner_radii.top_right, card_r);
        assert_eq!(resting.style().corner_radii.bottom_left, card_r);
        let _ = resting.into_any_element();

        // Surface helper keeps top corners rounded when square_top is false, and squares them
        // to 0px while preserving bottom corners when fused under the status tray.
        let mut open_surface =
            build_composer_surface(&idle, div(), theme.border_field(), false, false, &theme);
        assert_eq!(open_surface.style().corner_radii.top_left, card_r);
        assert_eq!(open_surface.style().corner_radii.top_right, card_r);
        let _ = open_surface.into_any_element();

        // Active tray (background_task_count == 1): wraps composer in transparent dock column,
        // squares composer-surface top corners, and mounts 26px StatusTrayCard fused above it.
        let mut with_bg = rich_state();
        with_bg.background_task_count = 1;
        let mut dock = render_composer(&with_bg, &theme, |_, _, _| {});
        assert_eq!(dock.style().background, None);
        assert_eq!(dock.style().border_widths.top, None);
        assert_eq!(dock.style().max_size.width, Some(px(960.0).into()));
        let _ = dock.into_any_element();

        let mut fused_surface =
            build_composer_surface(&with_bg, div(), theme.border_field(), true, true, &theme);
        assert_eq!(fused_surface.style().corner_radii.top_left, zero);
        assert_eq!(fused_surface.style().corner_radii.top_right, zero);
        assert_eq!(fused_surface.style().corner_radii.bottom_left, card_r);
        assert_eq!(fused_surface.style().corner_radii.bottom_right, card_r);
        let _ = fused_surface.into_any_element();

        let mut tray = render_status_tray(&with_bg, theme.border_field(), &theme, &handler);
        assert_eq!(tray.style().size.height, Some(px(26.0).into()));
        assert_eq!(tray.style().background, Some(theme.composer_fill().into()));
        assert_eq!(tray.style().border_color, Some(theme.border_field()));
        assert_eq!(tray.style().border_widths.top, one);
        assert_eq!(tray.style().border_widths.left, one);
        assert_eq!(tray.style().border_widths.right, one);
        assert_eq!(tray.style().border_widths.bottom, zero);
        assert_eq!(tray.style().corner_radii.top_left, card_r);
        assert_eq!(tray.style().corner_radii.top_right, card_r);
        assert_eq!(tray.style().corner_radii.bottom_left, zero);
        assert_eq!(tray.style().corner_radii.bottom_right, zero);
        let _ = tray.into_any_element();

        // Grip pill (show_status_grip == true with 0 background tasks) omits the tray (only the
        // grip attaches a click handler) while keeping composer-surface top corners rounded.
        let mut grip_only = ComposerState {
            show_status_grip: true,
            ..ComposerState::default()
        };
        let mut grip_dock = render_composer(&grip_only, &theme, |_, _, _| {});
        assert_eq!(grip_dock.style().background, None);
        let _ = grip_dock.into_any_element();

        let grip_wrap_handler: ActionHandler = Rc::new(|_, _, _| {});
        let _ = wrap_composer_with_status_stack(
            div(),
            COMPOSER_MAX_WIDTH_PX,
            &grip_only,
            theme.border_control(),
            &theme,
            &grip_wrap_handler,
        )
        .into_any_element();
        assert_eq!(Rc::strong_count(&grip_wrap_handler), 2);

        let tray_wrap_handler: ActionHandler = Rc::new(|_, _, _| {});
        let _ = wrap_composer_with_status_stack(
            div(),
            COMPOSER_MAX_WIDTH_PX,
            &with_bg,
            theme.border_field(),
            &theme,
            &tray_wrap_handler,
        )
        .into_any_element();
        assert_eq!(Rc::strong_count(&tray_wrap_handler), 3);

        grip_only.background_task_count = 1;
        grip_only.status_stack_expanded = true;
        let _ = render_status_tray(&grip_only, theme.border_control(), &theme, &handler)
            .into_any_element();

        let grip_handler: ActionHandler = Rc::new(|_, _, _| {});
        let mut grip_btn = render_status_drawer_toggle(&theme, &grip_handler);
        assert_eq!(Rc::strong_count(&grip_handler), 2);
        assert_eq!(
            grip_btn.style().size.width,
            Some(px(GRIP_HIT_WIDTH_PX).into())
        );
        assert_eq!(
            grip_btn.style().size.height,
            Some(px(GRIP_HIT_HEIGHT_PX).into())
        );
        assert_eq!(
            grip_btn.style().inset.top,
            Some(px(GRIP_TOP_OFFSET_PX).into())
        );
        assert_eq!(
            grip_btn.style().mouse_cursor,
            Some(CursorStyle::PointingHand)
        );
        drop(grip_btn);

        let mut pill = render_status_grip_pill(&theme);
        assert_eq!(pill.style().size.width, Some(px(28.0).into()));
        assert_eq!(pill.style().size.height, Some(px(3.0).into()));
        assert_eq!(
            pill.style().background,
            Some(theme.text_tertiary().opacity(GRIP_REST_OPACITY).into())
        );
        let _ = pill.into_any_element();

        // `portal-composer-edge` omits an unrounded `div` background so square corners never paint
        // outside the rounded bottom arc; `theme.stage()` is composited inside the rounded canvas.
        let mut edge = render_composer_edge(&idle, &theme);
        assert_eq!(edge.style().background, None);
        let _ = edge.into_any_element();
    }
}

#[test]
fn effort_pill_short_labels_voice_split_and_responsive_width_tiers() {
    use crate::model::effort_pill_label;
    use crate::toolbar::{
        EFFORT_CARET_SIZE_PX, VOICE_SPLIT_PAD_RIGHT_PX, VOICE_TOGGLE_MARGIN_LEFT_PX,
        VOICE_TOGGLE_WIDTH_PX,
    };
    use gpui::{CursorStyle, FlexWrap};

    for (lvl, expected) in [
        (EffortLevel::Minimal, "Min"),
        (EffortLevel::Low, "Low"),
        (EffortLevel::Medium, "Med"),
        (EffortLevel::High, "High"),
        (EffortLevel::ExtraHigh, "XHigh"),
        (EffortLevel::Max, "Max"),
        (EffortLevel::Ultra, "Ultra"),
    ] {
        assert_eq!(lvl.short_label(), expected);
    }
    for (raw, expected) in [
        ("Medium", "Med"),
        ("Minimal", "Min"),
        ("Extra High", "XHigh"),
        ("none", "Off"),
        ("Med", "Med"),
        ("Ultra→Max", "Ultra→Max"),
        ("…", "…"),
        ("   ", ""),
    ] {
        assert_eq!(effort_pill_label(raw), expected);
    }

    assert_eq!(EFFORT_CARET_SIZE_PX, 10.0);
    assert_eq!(
        CONTROL_SIZE_PX
            + VOICE_TOGGLE_MARGIN_LEFT_PX
            + VOICE_TOGGLE_WIDTH_PX
            + VOICE_SPLIT_PAD_RIGHT_PX,
        49.0
    );

    for theme in [Theme::dark(), Theme::light()] {
        let idle = ComposerState::default();
        let toggle_handler: ActionHandler = Rc::new(|_, _, _| {});
        let mut toggle = render_voice_toggle(&idle, &theme, &toggle_handler);
        assert_eq!(
            toggle.style().size.width,
            Some(px(VOICE_TOGGLE_WIDTH_PX).into())
        );
        assert_eq!(toggle.style().size.height, Some(px(CONTROL_SIZE_PX).into()));
        assert_eq!(
            toggle.style().margin.left,
            Some(px(VOICE_TOGGLE_MARGIN_LEFT_PX).into())
        );
        assert_eq!(toggle.style().mouse_cursor, Some(CursorStyle::PointingHand));
        assert_eq!(toggle.style().opacity, None);
        assert_eq!(toggle.style().background, None);
        assert_eq!(Rc::strong_count(&toggle_handler), 2);
        drop(toggle);

        let transcribing = ComposerState {
            transcribing: true,
            ..ComposerState::default()
        };
        let mut disabled_toggle = render_voice_toggle(&transcribing, &theme, &toggle_handler);
        assert_eq!(
            disabled_toggle.style().mouse_cursor,
            Some(CursorStyle::Arrow)
        );
        assert_eq!(
            disabled_toggle.style().opacity,
            Some(theme.opacity_disabled())
        );
        assert_eq!(Rc::strong_count(&toggle_handler), 1);
        let _ = disabled_toggle.into_any_element();

        let handler: ActionHandler = Rc::new(|_, _, _| {});
        let mut wide_tools = render_tools(
            &idle,
            ComposerAnchors::default(),
            None,
            ComposerWidthTier::Wide,
            &theme,
            &handler,
        );
        assert_eq!(wide_tools.style().flex_wrap, None);
        let _ = wide_tools.into_any_element();

        let mut tight_tools = render_tools(
            &idle,
            ComposerAnchors::default(),
            None,
            ComposerWidthTier::Tight,
            &theme,
            &handler,
        );
        assert_eq!(tight_tools.style().flex_wrap, Some(FlexWrap::Wrap));
        let _ = tight_tools.into_any_element();
    }

    for (w, expected) in [
        (None, ComposerWidthTier::Wide),
        (Some(0.0), ComposerWidthTier::Wide),
        (Some(f32::NAN), ComposerWidthTier::Wide),
        (Some(521.0), ComposerWidthTier::Wide),
        (Some(520.0), ComposerWidthTier::Narrow),
        (Some(462.0), ComposerWidthTier::Narrow),
        (Some(380.0), ComposerWidthTier::Stacked),
        (Some(320.0), ComposerWidthTier::Tight),
        (Some(224.0), ComposerWidthTier::Tight),
    ] {
        assert_eq!(ComposerWidthTier::from_width(w), expected);
    }

    let bounds = TriggerBounds::new();
    assert_eq!(bounds.width_tier(), ComposerWidthTier::Wide);
    assert!(!bounds.record_container_width(852.0));
    assert!(bounds.record_container_width(462.0));
    assert_eq!(bounds.width_tier(), ComposerWidthTier::Narrow);
    assert!(!bounds.record_container_width(400.0));
    assert!(bounds.record_container_width(224.0));
    assert_eq!(bounds.width_tier(), ComposerWidthTier::Tight);
    assert!(!bounds.record_container_width(224.0));
    assert!(!bounds.record_container_width(-10.0));

    let narrow_empty = ComposerState {
        workspace_label: Some("home".into()),
        branch_label: Some(strings::STATUS_STACK_CODING_NO_BRANCH.into()),
        model_display: "Mock Reasoning Pro".into(),
        effort_label: "Medium".into(),
        effort_levels: vec![EffortLevel::Medium],
        background_task_count: 1,
        ..ComposerState::default()
    };
    let _ = render_composer_with_bounds(&narrow_empty, None, &bounds, &Theme::dark(), |_, _, _| {})
        .into_any_element();
    let _ =
        render_composer_with_bounds(&rich_state(), None, &bounds, &Theme::light(), |_, _, _| {})
            .into_any_element();

    bounds.clear();
    assert_eq!(bounds.width_tier(), ComposerWidthTier::Wide);
}
