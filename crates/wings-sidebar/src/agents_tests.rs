use super::*;
use crate::model::{
    BranchClusterModel, ChatRowModel, ProjectRowModel, SessionDotState, StatusIndicatorKind,
};
use crate::rows::status_indicator_color;
use gpui::IntoElement;

#[test]
fn selected_bot_and_inactive_agent_cards_use_directional_gradients() {
    for theme in [Theme::dark(), Theme::light()] {
        let selected = AgentCardModel {
            profile: "default".into(),
            display_name: "Hermes".into(),
            project_count: 5,
            active_chat_count: 138,
            selected: true,
            dot_state: SessionDotState::Working,
            is_bot: false,
        };
        let mut card = render_agent_card(&selected, 0, &theme, |_, _, _| {});
        assert_eq!(
            card.style().background,
            Some(agent_card_gradient(&selected, &theme, None).into())
        );
        assert_eq!(
            card.style().border_color,
            Some(theme.color(colors::PORTAL_SIDEBAR_AGENT_RULE_OPEN))
        );
        if theme.is_dark() {
            let shadows = card.style().box_shadow.as_deref().expect("dark shadows");
            assert_eq!(shadows.len(), 2);
            assert_eq!(shadows[0].blur_radius, px(0.0));
            assert_eq!(shadows[1].blur_radius, css_shadow_blur(4.0));
        }
        assert!(selected.shows_running_arc());
        assert_eq!(selected.status_indicator(), StatusIndicatorKind::Spinner);
        let _ = card.into_any_element();

        let attention = AgentCardModel {
            profile: "ops".into(),
            display_name: "Ops".into(),
            project_count: 0,
            active_chat_count: 2,
            selected: false,
            dot_state: SessionDotState::NeedsInput,
            is_bot: true,
        };
        assert!(!attention.shows_running_arc());
        assert_eq!(
            attention.status_indicator(),
            StatusIndicatorKind::NeedsInputDot
        );
        let mut inactive = render_agent_card(&attention, 1, &theme, |_, _, _| {});
        assert_eq!(
            inactive.style().background,
            Some(agent_card_gradient(&attention, &theme, None).into())
        );
        let _ = inactive.into_any_element();

        let mut bot_selected = attention;
        bot_selected.selected = true;
        let mut bot_card = render_agent_card(&bot_selected, 2, &theme, |_, _, _| {});
        assert_eq!(
            bot_card.style().background,
            Some(agent_card_gradient(&bot_selected, &theme, None).into())
        );
        assert_eq!(
            bot_card.style().border_color,
            Some(theme.color(colors::PORTAL_SIDEBAR_AGENT_RULE_BOT))
        );
        if theme.is_dark() {
            let ground = theme.sidebar_background();
            let open_expected = linear_gradient(
                115.0,
                linear_color_stop(
                    ground.blend(theme.color(colors::PORTAL_RAW_AGENT_CHAT_FROM)),
                    0.0,
                ),
                linear_color_stop(
                    ground.blend(theme.color(colors::PORTAL_RAW_AGENT_CHAT_TO)),
                    1.0,
                ),
            );
            let bot_expected = linear_gradient(
                125.0,
                linear_color_stop(
                    ground.blend(theme.color(colors::PORTAL_RAW_AGENT_BOT_FROM)),
                    0.0,
                ),
                linear_color_stop(
                    ground.blend(theme.color(colors::PORTAL_RAW_AGENT_BOT_TO)),
                    1.0,
                ),
            );
            let idle_expected = linear_gradient(
                135.0,
                linear_color_stop(
                    ground.blend(theme.color(colors::PORTAL_RAW_AGENT_IDLE_FROM)),
                    0.0,
                ),
                linear_color_stop(
                    ground.blend(theme.color(colors::PORTAL_RAW_AGENT_IDLE_TO)),
                    1.0,
                ),
            );
            assert_eq!(agent_card_gradient(&selected, &theme, None), open_expected);
            assert_eq!(
                agent_card_gradient(&bot_selected, &theme, None),
                bot_expected
            );
            assert_eq!(
                agent_card_gradient(
                    &AgentCardModel {
                        selected: false,
                        ..selected
                    },
                    &theme,
                    None,
                ),
                idle_expected
            );
            assert_ne!(open_expected, bot_expected);
            assert_ne!(open_expected, idle_expected);
        }
        let _ = bot_card.into_any_element();
    }
}

#[test]
fn agents_section_filters_hidden_profiles() {
    let mut state = SidebarState {
        agents: vec![
            AgentCardModel {
                profile: "primary-agent".into(),
                display_name: "Hermes".into(),
                selected: true,
                ..AgentCardModel::default()
            },
            AgentCardModel {
                profile: "scout".into(),
                display_name: "Scout".into(),
                ..AgentCardModel::default()
            },
        ],
        ..SidebarState::default()
    };
    assert_eq!(state.visible_agents().len(), 2);
    let _ = render_agents_section(&state, &Theme::dark(), |_, _, _| {}).into_any_element();

    state.hidden_agents.push("scout".into());
    assert_eq!(state.visible_agents().len(), 1);
    assert_eq!(state.visible_agents()[0].profile, "primary-agent");
    let _ = render_agents_section(&state, &Theme::dark(), |_, _, _| {}).into_any_element();
}

#[test]
fn bot_agent_card_uses_open_chat_tint_when_regular_chat_is_selected() {
    let bot = AgentCardModel {
        profile: "bot-agent".into(),
        display_name: "Atlas".into(),
        active_chat_count: 2,
        selected: true,
        is_bot: true,
        dot_state: SessionDotState::Idle,
        ..AgentCardModel::default()
    };
    let plain = AgentCardModel {
        is_bot: false,
        ..bot.clone()
    };
    let unselected_bot = AgentCardModel {
        selected: false,
        ..bot.clone()
    };

    assert!(is_bot_chat_focused(&bot, false));
    assert!(!is_bot_chat_focused(&bot, true));
    assert!(!is_bot_chat_focused(&plain, false));
    assert!(!is_bot_chat_focused(&unselected_bot, false));

    let dark = Theme::dark();
    let handler: SidebarActionHandler = Rc::new(|_, _, _| {});
    let mut with_child_chat = render_agent_card_styled(&bot, None, false, None, 0, &dark, &handler);
    let mut with_bot_chat = render_agent_card_styled(&bot, None, true, None, 1, &dark, &handler);
    assert_eq!(
        with_child_chat.style().background,
        Some(agent_card_gradient(&plain, &dark, None).into())
    );
    assert_eq!(
        with_child_chat.style().border_color,
        Some(dark.token_color(
            "portal-sidebar-agent-rule-open",
            colors::PORTAL_SIDEBAR_AGENT_RULE_OPEN,
        ))
    );
    assert_eq!(
        with_bot_chat.style().background,
        Some(agent_card_gradient(&bot, &dark, None).into())
    );
    assert_eq!(
        with_bot_chat.style().border_color,
        Some(dark.token_color(
            "portal-sidebar-agent-rule-bot",
            colors::PORTAL_SIDEBAR_AGENT_RULE_BOT,
        ))
    );
    assert_ne!(
        with_child_chat.style().background,
        with_bot_chat.style().background
    );
    let _ = (
        with_child_chat.into_any_element(),
        with_bot_chat.into_any_element(),
    );

    // Mirrors `overview-bot-agent-screen-off`: `bot-agent` selected with `bot-chat-001` active.
    let mut state = SidebarState {
        agents: vec![bot.clone()],
        selected_agent: Some("bot-agent".into()),
        clusters: vec![BranchClusterModel::leaf(ChatRowModel {
            id: "bot-chat-001".into(),
            title: "Screen status check".into(),
            selected: true,
            ..ChatRowModel::default()
        })],
        ..SidebarState::default()
    };
    assert!(state.has_selected_session());
    assert!(!is_bot_chat_focused(
        &state.agents[0],
        state.has_selected_session()
    ));

    // Selection inside per-agent maps also counts as a regular chat.
    state.clusters[0].parent.selected = false;
    assert!(!state.has_selected_session());
    state.agent_projects.insert(
        "other".into(),
        vec![ProjectRowModel {
            id: "p1".into(),
            name: "proj".into(),
            sessions: vec![ChatRowModel {
                id: "s-proj".into(),
                selected: true,
                ..ChatRowModel::default()
            }],
            ..ProjectRowModel::default()
        }],
    );
    assert!(state.has_selected_session());
}

#[test]
fn collapsed_live_agent_card_renders_animated_indicator_for_live_states() {
    let dark = Theme::dark();
    let handler: SidebarActionHandler = Rc::new(|_, _, _| {});
    for (dot_state, want_kind) in [
        (SessionDotState::Working, StatusIndicatorKind::Spinner),
        (
            SessionDotState::Delegating,
            StatusIndicatorKind::BackgroundGlyph,
        ),
        (
            SessionDotState::Background,
            StatusIndicatorKind::BackgroundGlyph,
        ),
        (
            SessionDotState::NeedsInput,
            StatusIndicatorKind::NeedsInputDot,
        ),
    ] {
        let agent = AgentCardModel {
            profile: "worker".into(),
            display_name: "Worker".into(),
            active_chat_count: 1,
            dot_state,
            ..AgentCardModel::default()
        };
        assert_eq!(agent.status_indicator(), want_kind);
        assert!(status_indicator_color(want_kind, &dark).is_some());
        let state = SidebarState {
            agents: vec![agent.clone()],
            ..SidebarState::default()
        };
        let _ = render_agents_section(&state, &dark, |_, _, _| {}).into_any_element();
        let _ = render_agent_card_styled(&agent, None, false, Some(want_kind), 0, &dark, &handler)
            .into_any_element();
    }
}

#[test]
fn visible_agents_uses_hash_filter_and_context_menu_sanitizes_non_finite_anchor() {
    use crate::model::SidebarContextMenu;

    let mut state = SidebarState::default();
    for idx in 0..2_000 {
        state.agents.push(AgentCardModel {
            profile: format!("agent-{idx}"),
            display_name: format!("Agent {idx}"),
            ..AgentCardModel::default()
        });
    }
    assert_eq!(state.visible_agents().len(), 2_000);

    for idx in (0..2_000).step_by(2) {
        state.hidden_agents.push(format!("agent-{idx}"));
    }
    state.hidden_agents.push("agent-0".into());
    state.hidden_agents.push("missing".into());
    let visible: Vec<&str> = state
        .visible_agents()
        .iter()
        .map(|a| a.profile.as_str())
        .collect();
    assert_eq!(visible.len(), 1_000);
    assert_eq!(visible.first().copied(), Some("agent-1"));
    assert_eq!(visible.last().copied(), Some("agent-1999"));

    for bad in [
        point(px(f32::NAN), px(f32::INFINITY)),
        point(px(f32::NEG_INFINITY), px(f32::NAN)),
    ] {
        let mut s = SidebarState::default();
        assert!(s.apply(SidebarAction::OpenContextMenu {
            session_id: "s-1".into(),
            pinned: false,
            anchor: bad,
        }));
        assert_eq!(
            s.context_menu,
            Some(SidebarContextMenu {
                session_id: "s-1".into(),
                pinned: false,
                archived: false,
                anchor: point(px(0.0), px(0.0)),
            })
        );
        // Repeating the same NaN/inf anchor is idempotent instead of returning true forever.
        assert!(!s.apply(SidebarAction::OpenContextMenu {
            session_id: "s-1".into(),
            pinned: false,
            anchor: bad,
        }));
    }

    assert!(state.apply(SidebarAction::OpenContextMenu {
        session_id: "s-2".into(),
        pinned: true,
        anchor: point(px(42.0), px(f32::NAN)),
    }));
    assert_eq!(
        state.context_menu.as_ref().map(|m| m.anchor),
        Some(point(px(42.0), px(0.0)))
    );
}

#[test]
fn default_orb_mask_and_absent_spec_classification_match_portal() {
    use crate::avatar::{
        AvatarContentKind, PortalOrbMask, classify_avatar_content_for, default_orb_mask_for,
        resolve_orb_mask,
    };

    let cases = [
        ("", PortalOrbMask::Blue),
        ("   ", PortalOrbMask::Blue),
        ("default", PortalOrbMask::Blue),
        ("  default  ", PortalOrbMask::Blue),
        ("hermes", PortalOrbMask::Green),
        ("primary-agent", PortalOrbMask::Green),
        ("bot-agent", PortalOrbMask::Green),
        ("  bot-agent  ", PortalOrbMask::Green),
        ("secondary-agent", PortalOrbMask::Violet),
        ("scout", PortalOrbMask::Pink),
        ("ops", PortalOrbMask::Yellow),
        ("reviewer", PortalOrbMask::Cyan),
    ];
    for (profile, expected) in cases {
        assert_eq!(
            default_orb_mask_for(profile),
            expected,
            "profile={profile:?}"
        );
    }

    // Empty/whitespace profile with `None` stays `DefaultRobot`; named profiles get hashed orbs.
    assert_eq!(
        classify_avatar_content_for("", None),
        AvatarContentKind::DefaultRobot
    );
    assert_eq!(
        classify_avatar_content_for("   ", None),
        AvatarContentKind::DefaultRobot
    );
    assert_eq!(
        classify_avatar_content_for("default", None),
        AvatarContentKind::Orb {
            index: 30,
            inverted: false,
        }
    );
    assert_eq!(
        classify_avatar_content_for("hermes", None),
        AvatarContentKind::Orb {
            index: 30,
            inverted: false,
        }
    );
    assert_eq!(
        classify_avatar_content_for("bot-agent", None),
        AvatarContentKind::Orb {
            index: 66,
            inverted: false,
        }
    );
    assert_eq!(
        classify_avatar_content_for("primary-agent", None),
        AvatarContentKind::Orb {
            index: 245,
            inverted: false,
        }
    );

    // Explicit overrides win (including CSS Color 4 space-separated `hsl(...)`); blank or
    // shape-only `orb:` tokens fall back to the profile's hashed mask.
    let red_override = AgentAvatarSpec {
        color_key: Some("red".into()),
        ..AgentAvatarSpec::default()
    };
    assert_eq!(
        resolve_orb_mask("bot-agent", Some(&red_override)),
        PortalOrbMask::Red
    );
    let hsl_green = AgentAvatarSpec {
        color_key: Some("hsl(111 68% 58%)".into()),
        ..AgentAvatarSpec::default()
    };
    assert_eq!(
        resolve_orb_mask("default", Some(&hsl_green)),
        PortalOrbMask::Green
    );
    let blank_color = AgentAvatarSpec {
        color_key: Some("   ".into()),
        ..AgentAvatarSpec::default()
    };
    assert_eq!(
        resolve_orb_mask("bot-agent", Some(&blank_color)),
        PortalOrbMask::Green
    );
    let shape_only = AgentAvatarSpec {
        mask_id: Some("orb:12:inv".into()),
        ..AgentAvatarSpec::default()
    };
    assert_eq!(
        resolve_orb_mask("bot-agent", Some(&shape_only)),
        PortalOrbMask::Green
    );
}

#[test]
fn parse_avatar_image_enforces_raster_dimension_caps() {
    use crate::avatar::{
        AvatarContentKind, MAX_AVATAR_DIM, classify_avatar_content_for, parse_avatar_image,
    };

    assert_eq!(MAX_AVATAR_DIM, 4096);

    for ok in [
        "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAEAAAABAA",
        "data:image/gif;base64,R0lGODlhABAAEIAAAAAAAP///ywAAAAAAQABAAACAkQBADs=",
        "data:image/jpeg;base64,/9j/wAALCBAAEAABAREA",
        "data:image/webp;base64,UklGRhYAAABXRUJQVlA4IAoAAAAAAACdASoAEAAQ",
        "data:image/webp;base64,UklGRhEAAABXRUJQVlA4TAUAAAAv/8//Aw==",
        "data:image/webp;base64,UklGRhYAAABXRUJQVlA4WAoAAAAAAAAA/w8A/w8A",
    ] {
        assert!(parse_avatar_image(ok).is_some(), "must accept {ok}");
    }

    for bad in [
        "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAAAAAAB",
        "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAAA",
        "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAEAEAAAAB",
        "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAABAB",
        "data:image/gif;base64,R0lGODlhAAABAIAAAAAAAP///ywAAAAAAQABAAACAkQBADs=",
        "data:image/gif;base64,R0lGODlhARABAIAAAAAAAP///ywAAAAAAQABAAACAkQBADs=",
        "data:image/gif;base64,R0lGODlh/////w==",
        "data:image/jpeg;base64,/9j/wAALCAAAAAEBAREA",
        "data:image/jpeg;base64,/9j/wAALCAABEAEBAREA",
        "data:image/jpeg;base64,/9j/4AAEQUH/wgALCAABEAEBAREA",
        "data:image/webp;base64,UklGRhYAAABXRUJQVlA4IAoAAAAAAACdASoAAAEA",
        "data:image/webp;base64,UklGRhYAAABXRUJQVlA4IAoAAAAAAACdASoBEAEA",
        "data:image/webp;base64,UklGRhEAAABXRUJQVlA4TAUAAAAvABAAAA==",
        "data:image/webp;base64,UklGRhYAAABXRUJQVlA4WAoAAAAAAAAAABAAAAAA",
        "data:image/webp;base64,UklGRhYAAABXRUJQVlA4WAoAAAAAAAAA/x8A/x8A",
    ] {
        assert!(parse_avatar_image(bad).is_none(), "must reject {bad}");
    }

    let bomb_spec = AgentAvatarSpec {
        image_url: Some("data:image/gif;base64,R0lGODlh/////w==".into()),
        ..AgentAvatarSpec::default()
    };
    assert_eq!(
        classify_avatar_content_for("bot-agent", Some(&bomb_spec)),
        AvatarContentKind::Orb {
            index: 66,
            inverted: false,
        }
    );
}

#[test]
fn open_agent_card_outline_uses_brand_ink_at_sixty_percent_opacity() {
    use gpui::Rgba;

    assert_eq!(AGENT_OUTLINE_OPACITY, 0.60);
    let handler: SidebarActionHandler = Rc::new(|_, _, _| {});
    let idle = AgentCardModel {
        profile: "bot-agent".into(),
        display_name: "Atlas".into(),
        is_bot: true,
        ..AgentCardModel::default()
    };
    let selected = AgentCardModel {
        profile: "primary-agent".into(),
        display_name: "Hermes".into(),
        selected: true,
        ..AgentCardModel::default()
    };
    let bot_selected = AgentCardModel {
        selected: true,
        ..idle.clone()
    };

    for theme in [Theme::dark(), Theme::light()] {
        let want_outline = theme.text_brand().opacity(AGENT_OUTLINE_OPACITY);
        for (agent, bot_focused, want_rest) in [
            (
                &idle,
                false,
                theme.token_color(
                    "portal-sidebar-agent-rule",
                    colors::PORTAL_SIDEBAR_AGENT_RULE,
                ),
            ),
            (
                &selected,
                false,
                theme.token_color(
                    "portal-sidebar-agent-rule-open",
                    colors::PORTAL_SIDEBAR_AGENT_RULE_OPEN,
                ),
            ),
            (
                &bot_selected,
                true,
                theme.token_color(
                    "portal-sidebar-agent-rule-bot",
                    colors::PORTAL_SIDEBAR_AGENT_RULE_BOT,
                ),
            ),
        ] {
            assert_eq!(
                agent_card_border_color(agent, bot_focused, true, &theme),
                want_outline
            );
            assert_eq!(
                agent_card_border_color(agent, bot_focused, false, &theme),
                want_rest
            );
            let mut open_card = render_agent_card_with_opts(
                agent,
                None,
                AgentCardRenderOpts {
                    bot_chat_focused: bot_focused,
                    outline_visible: true,
                    ..Default::default()
                },
                0,
                &theme,
                &handler,
            );
            assert_eq!(open_card.style().border_color, Some(want_outline));
            let _ = open_card.into_any_element();

            let mut rest_card = render_agent_card_with_opts(
                agent,
                None,
                AgentCardRenderOpts {
                    bot_chat_focused: bot_focused,
                    outline_visible: false,
                    ..Default::default()
                },
                1,
                &theme,
                &handler,
            );
            assert_eq!(rest_card.style().border_color, Some(want_rest));
            let _ = rest_card.into_any_element();
        }
    }

    // Verify dark/light composited SVG outline against `28e866ada7` (`--portal-text-brand` @ 0.60).
    let dark = Theme::dark();
    let dark_outline = Rgba::from(dark.text_brand().opacity(AGENT_OUTLINE_OPACITY));
    assert!((dark_outline.a - 0.60).abs() < 0.01);
    let to_u8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    assert_eq!(
        (
            to_u8(dark_outline.r),
            to_u8(dark_outline.g),
            to_u8(dark_outline.b)
        ),
        (133, 133, 255)
    );
    let light_outline = Rgba::from(Theme::light().text_brand().opacity(AGENT_OUTLINE_OPACITY));
    assert_eq!(
        (
            to_u8(light_outline.r),
            to_u8(light_outline.g),
            to_u8(light_outline.b)
        ),
        (0, 0, 242)
    );
}

#[test]
fn light_agent_card_ground_is_its_flat_fill_in_every_skin() {
    use wings_ui::ThemeSkin;

    let idle = AgentCardModel::default();
    let selected = AgentCardModel {
        selected: true,
        ..AgentCardModel::default()
    };
    // Portal light: one flat brand fill for every state; the CRT texture is a layer of its own.
    let portal = Theme::light();
    let expected = portal
        .sidebar_background()
        .blend(portal.color(colors::PORTAL_SURFACE_BRAND_CARD));
    for (agent, bot_focused) in [(&idle, false), (&selected, false), (&selected, true)] {
        let (angle, from, to) = agent_card_gradient_stops_for(agent, bot_focused, &portal, None);
        assert_eq!((angle, from, to), (180.0, expected, expected));
    }
    let hover = portal.token_color(
        "portal-sidebar-agent-hover",
        colors::PORTAL_SIDEBAR_AGENT_HOVER,
    );
    let (_, hovered, _) = agent_card_gradient_stops_for(&idle, false, &portal, Some(hover));
    assert_eq!(hovered, expected.blend(hover));

    for skin in [ThemeSkin::Noir, ThemeSkin::Mono] {
        for theme in [
            Theme::dark().with_skin(skin),
            Theme::light().with_skin(skin),
        ] {
            let (_, rest, _) = agent_card_gradient_stops_for(&idle, false, &theme, None);
            let (_, open, _) = agent_card_gradient_stops_for(&selected, false, &theme, None);
            assert_eq!(rest, theme.sidebar_background().blend(theme.card()));
            assert_ne!(rest, open);
        }
    }
}

#[test]
fn section_count_pill_uses_relative_line_height_and_tabular_nums() {
    use crate::rows::tabular_nums;

    assert_eq!(SECTION_COUNT_LINE_HEIGHT, 1.2);
    assert!((font_size::PORTAL_SIDEBAR_CAPTION * SECTION_COUNT_LINE_HEIGHT - 14.4).abs() < 1e-4);
    let expected_features = tabular_nums();
    for theme in [Theme::dark(), Theme::light()] {
        let mut pill = render_section_count_pill(3, &theme);
        let style = pill.style();
        assert_eq!(style.min_size.width, Some(px(23.0).into()));
        assert_eq!(style.padding.top, Some(px(3.0).into()));
        assert_eq!(style.padding.bottom, Some(px(3.0).into()));
        assert_eq!(style.padding.left, Some(px(8.0).into()));
        assert_eq!(style.padding.right, Some(px(8.0).into()));
        assert_eq!(
            style.corner_radii.top_left,
            Some(px(radius::PORTAL_SIDEBAR_COUNT_RADIUS).into())
        );
        assert_eq!(style.background, Some(theme.sidebar_count_fill().into()));
        assert_eq!(style.text.color, Some(theme.text_brand()));
        assert_eq!(
            style.text.font_size,
            Some(px(font_size::PORTAL_SIDEBAR_CAPTION).into())
        );
        assert_eq!(
            style.text.line_height,
            Some(relative(SECTION_COUNT_LINE_HEIGHT))
        );
        assert_ne!(style.text.line_height, Some(px(14.0).into()));
        assert_eq!(style.text.font_weight, Some(Theme::weight_semibold()));
        assert_eq!(style.text.font_features.as_ref(), Some(&expected_features));
        let _ = pill.into_any_element();
    }
}

#[test]
fn gateway_header_has_stable_id_and_valid_data_avatar_decodes_synchronously() {
    use std::sync::Arc;

    use gpui::{ElementId, ImageSource};

    use crate::avatar::parse_avatar_image;

    let handler: SidebarActionHandler = Rc::new(|_, _, _| {});
    for style in [SidebarStyle::Cards, SidebarStyle::Slim, SidebarStyle::Rows] {
        let header = render_gateway_header_with_style(
            "local".into(),
            HostConnectionState::Connected,
            true,
            style,
            &Theme::dark(),
            &handler,
        );
        assert_eq!(
            gpui::Element::id(&header),
            Some(ElementId::Name("sidebar-gateway-heading".into()))
        );
        let _ = header.into_any_element();
    }

    // Valid 1x1 GIF and PNG decode directly to a cached `Arc<RenderImage>` so the first paint
    // renders synchronously without a blank/solid-fill async-decode frame.
    let gif = "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAkQBADs=";
    let png = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
    for url in [gif, png] {
        assert!(matches!(
            (parse_avatar_image(url), parse_avatar_image(&format!(" {url} "))),
            (Some(ImageSource::Render(a)), Some(ImageSource::Render(b))) if Arc::ptr_eq(&a, &b)
        ));
    }
    assert!(matches!(
        parse_avatar_image("data:image/png;base64,iVBORw=="),
        Some(ImageSource::Image(_))
    ));
}
