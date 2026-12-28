use std::rc::Rc;
use std::sync::Arc;

use gpui::{CursorStyle, IntoElement, Styled, WhiteSpace, px};
use wings_icons::generated::Icon;
use wings_protocol::chat_items::{ArtifactKind, ChatItem, ChatItemsSummary, ScreenTone};
use wings_tokens::generated::colors;
use wings_ui::Theme;
use wings_ui::theme::{FONT_BODY, FONT_MONO};

use crate::model::{
    ActionHandler, AgentOverviewModel, NeedsYouItem, OverviewAction, OverviewAvatar,
    OverviewAvatarFormat, OverviewState, RoutineRowModel, SECTION_ITEMS, SECTION_ROUTINES,
    SECTION_SCREEN,
};
use crate::needs_you::render_needs_you_section;
use crate::sections::orb::{
    AGENT_ORB_SIZE_PX, DEFAULT_AGENT_AVATAR_INDEX, MAX_AVATAR_DIM, MAX_AVATAR_IMAGE_BYTES,
    ORB_RENDER_PX, PortalOrbMask, avatar_dims_allowed, default_avatar_index_for, render_agent_orb,
    render_agent_orb_with_override, render_orb_image, resolve_avatar_photo, resolve_orb_appearance,
    resolve_orb_appearance_with_override,
};
use crate::sections::{
    SCREEN_PLACEHOLDER_ICON_PX, filter_pill_hover_colors, heading_link, item_kind_icon,
    render_add_routine_button, render_agent_section, render_agent_section_with_handler,
    render_item_row, render_items_section, render_items_section_with_handler,
    render_new_routine_button, render_routine_row, render_routine_select, render_routines_section,
    render_routines_section_with_handler, render_screen_placeholder_icon, render_screen_subsection,
};
use crate::view::{
    AgentStatusKind, classify_agent_status, render_agent_status_dot, render_overview,
    render_pinned_tab, screen_dot_color,
};

fn sample_item() -> ChatItem {
    ChatItem {
        id: "item-1".into(),
        kind: ArtifactKind::File,
        value: "/srv/out/report.json".into(),
        href: "/srv/out/report.json".into(),
        label: "report.json".into(),
        badge: "JSON".into(),
        session_id: "chat-1".into(),
        timestamp_ms: 1_797_552_000_000,
    }
}

fn sample_routine() -> RoutineRowModel {
    RoutineRowModel {
        id: "r-1".into(),
        name: "Daily digest".into(),
        schedule_label: "Daily 09:00".into(),
        enabled: true,
        last_run_label: Some("1h ago".into()),
        failed: false,
        overdue: false,
        result: None,
    }
}

#[test]
fn sections_reuses_shared_font_mono() {
    assert_eq!(FONT_MONO, wings_ui::theme::FONT_MONO);
    assert_eq!(FONT_MONO, "JetBrains Mono");
}

#[test]
fn interactive_rows_and_heading_links_have_pointer_cursor_and_hover_styles() {
    let routine = sample_routine();
    let item = sample_item();

    for theme in [Theme::dark(), Theme::light()] {
        let handler: ActionHandler = Rc::new(|_, _, _| {});

        let hand = Some(CursorStyle::PointingHand);
        let mut routine_row = render_routine_row(0, &routine, &theme, &handler);
        assert!(Rc::strong_count(&handler) == 3 && routine_row.style().mouse_cursor.is_none());
        let mut routine_sel = render_routine_select(0, &routine, &theme, &handler);
        let s = routine_sel.style();
        assert!(s.gap.width == Some(px(10.0).into()) && s.min_size.height == Some(px(36.0).into()));
        assert!(s.mouse_cursor == hand && s.background.is_none() && s.padding.left.is_none());
        assert_eq!(Rc::strong_count(&handler), 4);
        let src = include_str!("sections.rs");
        let a = src.find("fn render_routine_select(").unwrap();
        let b = src.find("fn render_routine_row(").unwrap();
        let c = src.find("pub fn render_items_section(").unwrap();
        assert!(src[a..b].contains("Icon::Clock") && !src[b..c].contains("Icon::Clock"));
        assert!(src[b..c].contains("render_routine_select") && src[b..c].contains("ToggleRoutine"));
        let _ = (
            routine_row.into_any_element(),
            routine_sel.into_any_element(),
        );

        let mut item_row = render_item_row(0, &item, &theme, &handler);
        assert_eq!(
            item_row.style().mouse_cursor,
            Some(CursorStyle::PointingHand)
        );
        let _ = item_row.into_any_element();

        let mut link = heading_link(
            "overview-test-heading",
            "Routines",
            OverviewAction::OpenRoutines,
            &theme,
            &handler,
        );
        assert_eq!(link.style().mouse_cursor, Some(CursorStyle::PointingHand));
        let _ = link.into_any_element();
    }
}

#[test]
fn collapsing_sections_omits_bodies_without_attaching_body_handlers() {
    let mut state = OverviewState {
        agent: AgentOverviewModel {
            profile: "atlas".into(),
            display_name: "Atlas".into(),
            status_label: "Ready".into(),
            bot_mode_loaded: true,
            screen_tone: Some(ScreenTone::Off),
            screen_running: false,
            owner_connection_id: Some("local".into()),
            ..AgentOverviewModel::default()
        },
        active_connection_id: Some("local".into()),
        routines: vec![sample_routine()],
        items: ChatItemsSummary {
            items: vec![
                sample_item(),
                ChatItem {
                    id: "item-2".into(),
                    kind: ArtifactKind::Link,
                    value: "https://docs.example.test/guide".into(),
                    href: "https://docs.example.test/guide".into(),
                    label: "guide".into(),
                    badge: "LINK".into(),
                    session_id: "chat-1".into(),
                    timestamp_ms: 1_797_552_001_000,
                },
            ],
            file_count: 1,
            web_count: 1,
        },
        ..OverviewState::default()
    };

    let theme = Theme::dark();

    // Expanded (default): every body control retains a clone of handler.
    let h_screen_open: ActionHandler = Rc::new(|_, _, _| {});
    let _screen_open = render_screen_subsection(&state, &theme, &h_screen_open).expect("screen");
    // 1 (caller) + 1 (heading link) + 1 (preview card)
    assert_eq!(Rc::strong_count(&h_screen_open), 3);

    let h_routines_open: ActionHandler = Rc::new(|_, _, _| {});
    let _routines_open = render_routines_section_with_handler(&state, &theme, &h_routines_open);
    // 1 (caller) + 1 (heading) + 1 (add button) + 1 (row)
    assert_eq!(Rc::strong_count(&h_routines_open), 4);

    let h_items_open: ActionHandler = Rc::new(|_, _, _| {});
    let _items_open = render_items_section_with_handler(&state, &theme, &h_items_open);
    // 1 (caller) + 3 (filter pills) + 2 (item rows)
    assert_eq!(Rc::strong_count(&h_items_open), 6);

    // Collapsed: only header handlers remain attached.
    assert!(state.toggle_section(SECTION_SCREEN));
    assert!(state.toggle_section(SECTION_ROUTINES));
    assert!(state.toggle_section(SECTION_ITEMS));

    let h_screen_closed: ActionHandler = Rc::new(|_, _, _| {});
    let _screen_closed =
        render_screen_subsection(&state, &theme, &h_screen_closed).expect("screen heading");
    assert_eq!(Rc::strong_count(&h_screen_closed), 2);

    let h_routines_closed: ActionHandler = Rc::new(|_, _, _| {});
    let _routines_closed = render_routines_section_with_handler(&state, &theme, &h_routines_closed);
    assert_eq!(Rc::strong_count(&h_routines_closed), 3);

    let h_items_closed: ActionHandler = Rc::new(|_, _, _| {});
    let _items_closed = render_items_section_with_handler(&state, &theme, &h_items_closed);
    assert_eq!(Rc::strong_count(&h_items_closed), 1);
}

#[test]
fn root_and_standalone_sections_set_body_font_and_shifted_regular_weight() {
    let state = OverviewState {
        needs_you: vec![NeedsYouItem {
            id: "n-1".into(),
            kind: "approval".into(),
            title: "Approve".into(),
            subtitle: None,
            session_id: "chat-1".into(),
        }],
        ..OverviewState::default()
    };

    for theme in [Theme::dark(), Theme::light()] {
        let mut root = render_overview(&state, &theme, |_, _, _| {});
        assert_eq!(root.style().text.font_family.as_deref(), Some(FONT_BODY));
        assert_eq!(root.style().text.font_weight, Some(Theme::weight_regular()));
        let _ = root.into_any_element();

        let mut agent = render_agent_section(&state, &theme, |_, _, _| {});
        assert_eq!(agent.style().text.font_family.as_deref(), Some(FONT_BODY));
        assert_eq!(
            agent.style().text.font_weight,
            Some(Theme::weight_regular())
        );

        let mut routines = render_routines_section(&state, &theme, |_, _, _| {});
        assert_eq!(
            routines.style().text.font_family.as_deref(),
            Some(FONT_BODY)
        );
        assert_eq!(
            routines.style().text.font_weight,
            Some(Theme::weight_regular())
        );

        let mut items = render_items_section(&state, &theme, |_, _, _| {});
        assert_eq!(items.style().text.font_family.as_deref(), Some(FONT_BODY));
        assert_eq!(
            items.style().text.font_weight,
            Some(Theme::weight_regular())
        );

        let mut needs = render_needs_you_section(&state, &theme, |_, _, _| {}).expect("needs");
        assert_eq!(needs.style().text.font_family.as_deref(), Some(FONT_BODY));
        assert_eq!(
            needs.style().text.font_weight,
            Some(Theme::weight_regular())
        );

        let mut pill = render_pinned_tab(&theme);
        assert_eq!(pill.style().text.white_space, Some(WhiteSpace::Nowrap));
    }
}

#[test]
fn agent_status_classification_and_dot_styles_match_portal_css() {
    assert_eq!(
        classify_agent_status("Offline", true, true),
        AgentStatusKind::Offline
    );
    assert_eq!(
        classify_agent_status("Disconnected", false, false),
        AgentStatusKind::Offline
    );
    assert_eq!(
        classify_agent_status("Working", true, true),
        AgentStatusKind::NeedsYou
    );
    assert_eq!(
        classify_agent_status("Thinking", true, false),
        AgentStatusKind::Thinking
    );
    assert_eq!(
        classify_agent_status("Still working", true, false),
        AgentStatusKind::StillWorking
    );
    assert_eq!(
        classify_agent_status("Running in background", true, false),
        AgentStatusKind::Background
    );
    assert_eq!(
        classify_agent_status("Working", true, false),
        AgentStatusKind::Working
    );
    assert_eq!(
        classify_agent_status("Ready", false, false),
        AgentStatusKind::Ready
    );
    assert_eq!(
        classify_agent_status("", false, false),
        AgentStatusKind::Idle
    );

    for theme in [Theme::dark(), Theme::light()] {
        let raw_ink_40 = theme.token_color("portal-raw-ink-40", colors::PORTAL_RAW_INK_40);
        let raw_green = theme.color(colors::PORTAL_RAW_GREEN);

        let mut ready = render_agent_status_dot(AgentStatusKind::Ready, &theme);
        assert_eq!(ready.style().background, Some(raw_green.into()));
        assert_eq!(ready.style().border_widths.top, None);

        let mut thinking = render_agent_status_dot(AgentStatusKind::Thinking, &theme);
        assert_eq!(thinking.style().background, Some(raw_ink_40.into()));
        assert_ne!(
            thinking.style().background,
            Some(theme.status_working().into())
        );

        let mut offline = render_agent_status_dot(AgentStatusKind::Offline, &theme);
        assert_eq!(
            offline.style().background,
            Some(theme.text_primary().opacity(0.25).into())
        );

        let mut still = render_agent_status_dot(AgentStatusKind::StillWorking, &theme);
        assert_eq!(still.style().background, Some(theme.transparent().into()));
        assert_eq!(still.style().border_widths.top, Some(px(1.0).into()));
        assert_eq!(still.style().border_color, Some(theme.brand()));

        let mut bg = render_agent_status_dot(AgentStatusKind::Background, &theme);
        assert_eq!(bg.style().background, Some(theme.transparent().into()));
        assert_eq!(bg.style().border_widths.top, Some(px(1.0).into()));
        assert_eq!(bg.style().border_color, Some(raw_ink_40));

        // Live screen dot uses `--portal-raw-green`, not `--portal-status-online`.
        assert_eq!(
            screen_dot_color(Some(ScreenTone::Live), true, &theme),
            raw_green
        );
        assert_eq!(
            screen_dot_color(Some(ScreenTone::Human), true, &theme),
            theme.status_warning()
        );
        assert_eq!(
            screen_dot_color(Some(ScreenTone::Off), false, &theme),
            theme.text_quaternary()
        );
    }
}

#[test]
fn agent_header_is_non_interactive_and_screen_placeholder_is_16px_quaternary() {
    let state = OverviewState::default();
    let theme = Theme::dark();
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let _agent = render_agent_section_with_handler(&state, &theme, &handler, false);
    assert_eq!(Rc::strong_count(&handler), 1);

    assert_eq!(SCREEN_PLACEHOLDER_ICON_PX, 16.0);
    for t in [Theme::dark(), Theme::light()] {
        for tone in [
            Some(ScreenTone::Live),
            Some(ScreenTone::Off),
            Some(ScreenTone::Missing),
        ] {
            let mut glyph = render_screen_placeholder_icon(tone, &t);
            assert_eq!(glyph.style().size.width, Some(px(16.0).into()));
            assert_eq!(glyph.style().size.height, Some(px(16.0).into()));
            assert_eq!(glyph.style().text.color, Some(t.text_quaternary()));
        }
    }
}

#[test]
fn routines_add_and_empty_new_routine_buttons_match_portal_tokens() {
    let local_empty = OverviewState {
        agent: AgentOverviewModel {
            owner_connection_id: Some("local".into()),
            ..AgentOverviewModel::default()
        },
        active_connection_id: Some("local".into()),
        ..OverviewState::default()
    };
    let remote_empty = OverviewState {
        agent: AgentOverviewModel {
            owner_connection_id: Some("remote-1".into()),
            ..AgentOverviewModel::default()
        },
        active_connection_id: Some("local".into()),
        ..OverviewState::default()
    };

    for theme in [Theme::dark(), Theme::light()] {
        let h_add: ActionHandler = Rc::new(|_, _, _| {});
        let mut add = render_add_routine_button(&local_empty, &theme, &h_add).expect("add");
        assert_eq!(add.style().size.width, Some(px(24.0).into()));
        assert_eq!(add.style().size.height, Some(px(24.0).into()));
        assert_eq!(add.style().text.color, Some(theme.text_quaternary()));
        assert_eq!(add.style().mouse_cursor, Some(CursorStyle::PointingHand));

        let mut new_btn = render_new_routine_button(&theme, &h_add);
        assert_eq!(new_btn.style().size.height, Some(px(32.0).into()));
        assert_eq!(new_btn.style().text.color, Some(theme.text_brand()));
        assert_eq!(
            new_btn.style().text.font_weight,
            Some(Theme::weight_medium())
        );
        assert_eq!(
            new_btn.style().mouse_cursor,
            Some(CursorStyle::PointingHand)
        );

        // Local empty attaches: caller + heading link + header `+` + inline `New routine` = 4.
        let h_local: ActionHandler = Rc::new(|_, _, _| {});
        let _ = render_routines_section_with_handler(&local_empty, &theme, &h_local);
        assert_eq!(Rc::strong_count(&h_local), 4);

        // Remote empty attaches: caller + heading link = 2 (no `+` and no inline `New routine`).
        let h_remote: ActionHandler = Rc::new(|_, _, _| {});
        let _ = render_routines_section_with_handler(&remote_empty, &theme, &h_remote);
        assert_eq!(Rc::strong_count(&h_remote), 2);
    }
}

#[test]
fn filter_pill_hover_preserves_selected_contrast_and_file_icon_uses_pixel_file() {
    for theme in [Theme::dark(), Theme::light()] {
        assert_eq!(
            filter_pill_hover_colors(true, &theme),
            (theme.brand_selected(), theme.text_brand())
        );
        assert_ne!(
            filter_pill_hover_colors(true, &theme).0,
            theme.brand_chip_hover()
        );
        assert_eq!(
            filter_pill_hover_colors(false, &theme),
            (theme.row_hover(), theme.text_primary())
        );
    }
    assert_eq!(item_kind_icon(ArtifactKind::File), Icon::Files);
    assert_eq!(item_kind_icon(ArtifactKind::Image), Icon::Image);
    assert_eq!(item_kind_icon(ArtifactKind::Link), Icon::Globe);
}

#[test]
fn agent_orb_resolves_indices_and_masks_matching_portal_desktop() {
    assert_eq!(AGENT_ORB_SIZE_PX, 88.0);
    // Two pixels per point: sharp on high-density screens.
    assert_eq!(ORB_RENDER_PX as f32, 2.0 * AGENT_ORB_SIZE_PX);
    for key in ["", "   ", "default", "hermes"] {
        assert_eq!(default_avatar_index_for(key), DEFAULT_AGENT_AVATAR_INDEX);
    }
    // Cross-checked against 519585b `defaultAvatarIndexFor` + `resolveProfileColor` + `portalAgentSwatch`.
    for (key, want) in [
        ("", (30, PortalOrbMask::Blue)),
        ("default", (30, PortalOrbMask::Blue)),
        ("  default  ", (30, PortalOrbMask::Blue)),
        ("hermes", (30, PortalOrbMask::Green)),
        ("primary-agent", (245, PortalOrbMask::Green)),
        ("bot-agent", (66, PortalOrbMask::Green)),
        ("secondary-agent", (77, PortalOrbMask::Violet)),
    ] {
        assert_eq!(resolve_orb_appearance(key), want, "{key:?}");
    }
}

#[test]
fn render_agent_orb_builds_88px_sprite_across_themes_without_brand_card_blue() {
    let profiles = [
        ("", PortalOrbMask::Blue),
        ("default", PortalOrbMask::Blue),
        ("primary-agent", PortalOrbMask::Green),
        ("bot-agent", PortalOrbMask::Green),
        ("secondary-agent", PortalOrbMask::Violet),
    ];

    for theme in [Theme::dark(), Theme::light()] {
        for (profile, expected_mask) in profiles {
            let expected_bg =
                theme.token_color(expected_mask.token_name(), expected_mask.color_pair());
            let mut orb = render_agent_orb(profile, &theme);
            assert_eq!(orb.style().size.width, Some(px(88.0).into()));
            assert_eq!(orb.style().size.height, Some(px(88.0).into()));
            assert_eq!(orb.style().background, Some(expected_bg.into()));
            assert_ne!(
                orb.style().background,
                Some(theme.brand_card().into()),
                "overview orb for {profile:?} must not regress to legacy brand_card blue tile"
            );
            // Outer wrapper stays borderless so the 1px inset ring sits on the full-bleed image.
            assert_eq!(orb.style().border_widths.top, None);
            assert!(!orb.style().box_shadow.as_deref().unwrap_or(&[]).is_empty());
            let _ = orb.into_any_element();
        }

        // Plain & bot fixture agents resolve to green (not default brand blue) in both modes.
        let green = theme.token_color(
            PortalOrbMask::Green.token_name(),
            PortalOrbMask::Green.color_pair(),
        );
        let blue = theme.token_color(
            PortalOrbMask::Blue.token_name(),
            PortalOrbMask::Blue.color_pair(),
        );
        assert_ne!(green, blue);

        let bot_state = OverviewState {
            agent: AgentOverviewModel {
                profile: "bot-agent".into(),
                display_name: "Atlas".into(),
                status_label: "Ready".into(),
                bot_mode_loaded: true,
                screen_tone: Some(ScreenTone::Off),
                ..AgentOverviewModel::default()
            },
            ..OverviewState::default()
        };
        let _ = render_agent_section(&bot_state, &theme, |_, _, _| {}).into_any_element();
    }

    // Verify tile decode, 176x176 output, cache reuse, and top-left radial sheen tinting.
    let sheen = (255, 255, 255);
    let dark_green = (0, 242, 121);
    let light_green = (0, 122, 61);

    let first = render_orb_image(245, dark_green, sheen).expect("decode primary dark orb");
    let cached = render_orb_image(245, dark_green, sheen).expect("cache hit primary dark orb");
    assert_eq!(first.id, cached.id);
    assert_eq!(i32::from(first.size(0).width), 176);
    assert_eq!(i32::from(first.size(0).height), 176);

    let bgra = first.as_bytes(0).expect("BGRA frame bytes");
    assert_eq!(bgra.len(), 176 * 176 * 4);
    let hotspot = (42 * 176 + 53) * 4;
    let far_corner = (160 * 176 + 160) * 4;
    assert_eq!(bgra[hotspot + 3], 255);
    assert_eq!(bgra[far_corner + 3], 255);
    // Radial sheen peaks near (26, 21): measured ref-baseline-519585b is RGB(79, 245, 153).
    assert_eq!(
        (bgra[hotspot + 2], bgra[hotspot + 1], bgra[hotspot]),
        (79, 245, 153)
    );

    let light = render_orb_image(245, light_green, sheen).expect("decode primary light orb");
    assert_ne!(light.id, first.id);
    let light_bgra = light.as_bytes(0).expect("light BGRA frame bytes");
    // Measured ref-baseline-519585b light-mode-full-chat hotspot is RGB(79, 154, 107).
    assert_eq!(
        (
            light_bgra[hotspot + 2],
            light_bgra[hotspot + 1],
            light_bgra[hotspot]
        ),
        (79, 154, 107)
    );

    let bot = render_orb_image(66, dark_green, sheen).expect("decode bot dark orb");
    assert_ne!(bot.id, first.id);
    let bot_bgra = bot.as_bytes(0).expect("bot BGRA frame bytes");
    assert_ne!(bot_bgra, bgra);
}

// Valid 1x1 8-bit RGBA PNG (pixel RGB(18, 52, 86), alpha 255) with verified CRCs.
const TEST_PNG_1X1: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0,
    0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 156, 99, 16, 50, 9, 251, 15, 0, 2,
    148, 1, 156, 29, 91, 70, 95, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

#[test]
fn overview_avatar_none_and_empty_override_match_default_orb() {
    assert!(OverviewState::default().avatar_override.is_none());
    let empty = OverviewAvatar::default();
    assert!(resolve_avatar_photo(&empty).is_none());

    for profile in ["", "default", "primary-agent", "secondary-agent"] {
        let base_pair = resolve_orb_appearance(profile);
        assert_eq!(
            resolve_orb_appearance_with_override(profile, None),
            base_pair
        );
        assert_eq!(
            resolve_orb_appearance_with_override(profile, Some(&empty)),
            base_pair
        );
        for theme in [Theme::dark(), Theme::light()] {
            let mut base = render_agent_orb(profile, &theme);
            let mut none_ov = render_agent_orb_with_override(profile, None, &theme);
            let mut empty_ov = render_agent_orb_with_override(profile, Some(&empty), &theme);
            for el in [&mut none_ov, &mut empty_ov] {
                let (es, bs) = (el.style(), base.style());
                assert_eq!(
                    (es.size.width, es.size.height, &es.background),
                    (bs.size.width, bs.size.height, &bs.background)
                );
                assert_eq!(
                    (es.border_widths.top, es.corner_radii.top_left),
                    (bs.border_widths.top, bs.corner_radii.top_left)
                );
                assert_eq!(es.box_shadow, bs.box_shadow);
            }
            let _ = (
                base.into_any_element(),
                none_ov.into_any_element(),
                empty_ov.into_any_element(),
            );
        }
    }
}

#[test]
fn overview_avatar_color_and_shape_override_mask_and_sprite_index() {
    for (slug, expected) in [
        ("blue", PortalOrbMask::Blue),
        (" Violet ", PortalOrbMask::Violet),
        ("PINK", PortalOrbMask::Pink),
        ("red", PortalOrbMask::Red),
        ("orange", PortalOrbMask::Orange),
        ("yellow", PortalOrbMask::Yellow),
        ("green", PortalOrbMask::Green),
        ("cyan", PortalOrbMask::Cyan),
    ] {
        assert_eq!(PortalOrbMask::from_name(slug), Some(expected));
    }
    assert_eq!(PortalOrbMask::from_name(""), None);
    assert_eq!(PortalOrbMask::from_name("magenta"), None);

    // `primary-agent` defaults to (245, Green).
    let resolve =
        |ov: &OverviewAvatar| resolve_orb_appearance_with_override("primary-agent", Some(ov));
    for (color, expected_mask) in [
        ("red", PortalOrbMask::Red),
        ("#ff1493", PortalOrbMask::Pink),
        ("#0ff", PortalOrbMask::Cyan),
        ("#808080", PortalOrbMask::Blue),
        ("hsl(23, 90%, 50%)", PortalOrbMask::Orange),
        ("hsla(358 80% 50% / 0.8)", PortalOrbMask::Red),
        ("HSL(-120, 100%, 50%)", PortalOrbMask::Blue),
        ("   ", PortalOrbMask::Green),
    ] {
        let ov = OverviewAvatar {
            color: Some(color.into()),
            ..Default::default()
        };
        assert_eq!(resolve(&ov), (245, expected_mask), "color={color:?}");
    }
    for (shape, expected_index) in [(0, 0), (7, 7), (255, 255), (256, 245), (u16::MAX, 245)] {
        let ov = OverviewAvatar {
            shape: Some(shape),
            ..Default::default()
        };
        assert_eq!(resolve(&ov), (expected_index, PortalOrbMask::Green));
    }
    let both = OverviewAvatar {
        color: Some("pink".into()),
        shape: Some(7),
        ..Default::default()
    };
    assert_eq!(resolve(&both), (7, PortalOrbMask::Pink));
    for theme in [Theme::dark(), Theme::light()] {
        let mut base = render_agent_orb("primary-agent", &theme);
        let mut overridden = render_agent_orb_with_override("primary-agent", Some(&both), &theme);
        let pink = theme.token_color("portal-orb-mask-pink", colors::PORTAL_ORB_MASK_PINK);
        assert_eq!(overridden.style().background, Some(pink.into()));
        assert_ne!(overridden.style().background, base.style().background);
        let _ = (base.into_any_element(), overridden.into_any_element());
    }

    let default_img = render_orb_image(245, (0, 242, 121), (255, 255, 255)).expect("default");
    let shifted_idx = render_orb_image(7, (0, 242, 121), (255, 255, 255)).expect("shape 7");
    let shifted_rgb = render_orb_image(7, (255, 64, 160), (255, 255, 255)).expect("pink 7");
    assert_ne!(default_img.as_bytes(0), shifted_idx.as_bytes(0));
    assert_ne!(shifted_idx.as_bytes(0), shifted_rgb.as_bytes(0));
}

#[test]
fn overview_avatar_raster_png_renders_and_caches_and_rejects_svg_or_bad_bytes() {
    use OverviewAvatarFormat as Fmt;
    for (mime, expected) in [
        ("image/png", Some(Fmt::Png)),
        (" IMAGE/JPEG ", Some(Fmt::Jpeg)),
        ("image/jpg", Some(Fmt::Jpeg)),
        ("image/webp;base64", Some(Fmt::Webp)),
        ("image/gif", Some(Fmt::Gif)),
        ("image/svg+xml", None),
        ("IMAGE/SVG+XML;charset=utf-8", None),
        ("image/bmp", None),
        ("application/pdf", None),
        ("", None),
    ] {
        assert_eq!(Fmt::from_mime(mime), expected, "mime={mime}");
    }

    let av = |m: &str, b: &[u8]| OverviewAvatar {
        image_mime: Some(m.into()),
        image_bytes: Some(Arc::from(b)),
        ..OverviewAvatar::default()
    };
    let png_avatar = av("image/png", TEST_PNG_1X1);
    let png_bytes = Arc::clone(png_avatar.image_bytes.as_ref().unwrap());
    let first = resolve_avatar_photo(&png_avatar).expect("valid 1x1 PNG decodes");
    let cached = resolve_avatar_photo(&png_avatar).expect("same Arc hits cache");
    assert!(Arc::ptr_eq(&first, &cached));
    assert_eq!(
        (
            i32::from(first.size(0).width),
            i32::from(first.size(0).height)
        ),
        (1, 1)
    );
    assert_eq!(first.as_bytes(0), Some([86, 52, 18, 255].as_slice()));

    let other = resolve_avatar_photo(&av("image/png", TEST_PNG_1X1)).expect("distinct Arc decodes");
    assert!(!Arc::ptr_eq(&first, &other));

    let svg_avatar = OverviewAvatar {
        color: Some("orange".into()),
        shape: Some(12),
        ..av(
            "image/svg+xml",
            b"<svg xmlns='http://www.w3.org/2000/svg'/>",
        )
    };
    let empty_avatar = av("image/png", &[]);
    let corrupt_avatar = av("image/png", b"not-a-valid-png");
    let oversized_avatar = av("image/png", &vec![0u8; MAX_AVATAR_IMAGE_BYTES + 1]);
    let missing_mime = OverviewAvatar {
        image_bytes: Some(png_bytes),
        ..Default::default()
    };
    let missing_bytes = OverviewAvatar {
        image_mime: Some("image/png".into()),
        ..Default::default()
    };
    for rejected in [
        &svg_avatar,
        &empty_avatar,
        &corrupt_avatar,
        &corrupt_avatar,
        &oversized_avatar,
        &missing_mime,
        &missing_bytes,
    ] {
        assert!(resolve_avatar_photo(rejected).is_none());
    }

    for theme in [Theme::dark(), Theme::light()] {
        let mut orb = render_agent_orb_with_override("primary-agent", Some(&png_avatar), &theme);
        assert_eq!(orb.style().size.width, Some(px(88.0).into()));
        assert_eq!(orb.style().size.height, Some(px(88.0).into()));
        assert_eq!(orb.style().border_widths.top, None);
        assert!(!orb.style().box_shadow.as_deref().unwrap_or(&[]).is_empty());
        let mut svg_fb = render_agent_orb_with_override("primary-agent", Some(&svg_avatar), &theme);
        let orange = theme.token_color("portal-orb-mask-orange", colors::PORTAL_ORB_MASK_ORANGE);
        assert_eq!(svg_fb.style().background, Some(orange.into()));
        assert_eq!(svg_fb.style().border_widths.top, None);
        let mut state = OverviewState {
            avatar_override: Some(png_avatar.clone()),
            ..Default::default()
        };
        let _ = (orb.into_any_element(), svg_fb.into_any_element());
        let _ = render_overview(&state, &theme, |_, _, _| {}).into_any_element();
        state.avatar_override = Some(empty_avatar.clone());
        let _ = render_overview(&state, &theme, |_, _, _| {}).into_any_element();
    }
}

#[test]
fn overview_avatar_enforces_raster_dimension_cap() {
    use OverviewAvatarFormat as F;
    assert_eq!(MAX_AVATAR_DIM, 4096);
    let png = |b: &[u8]| avatar_dims_allowed(F::Png, b);
    let gif = |b: &[u8]| avatar_dims_allowed(F::Gif, b);
    let jpg = |b: &[u8]| avatar_dims_allowed(F::Jpeg, b);
    let webp = |b: &[u8]| avatar_dims_allowed(F::Webp, b);
    assert!(png(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\x10\0\0\0\x10\0"));
    assert!(gif(b"GIF89a\0\x10\0\x10"));
    assert!(jpg(
        b"\xff\xd8\xff\xe0\0\x02\xff\xff\xc2\0\x07\x08\x10\0\x10\0"
    ));
    assert!(webp(
        b"RIFF\x16\0\0\0WEBPVP8X\x0a\0\0\0\0\0\0\0\xff\x0f\0\xff\x0f\0"
    ));
    assert!(webp(
        b"RIFF\x11\0\0\0WEBPVP8L\x05\0\0\0\x2f\xff\xcf\xff\x03"
    ));
    assert!(webp(
        b"RIFF\x16\0\0\0WEBPVP8 \x0a\0\0\0\0\0\0\x9d\x01\x2a\x01\0\x01\0"
    ));
    let (bad_gif, zero_png) = (
        b"GIF89a\xff\xff\xff\xff",
        b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\0\0\0\0\x01",
    );
    let bad_webp = b"RIFF\x16\0\0\0WEBPVP8X\x0a\0\0\0\0\0\0\0\xff\x1f\0\xff\x1f\0";
    assert!(!png(zero_png) && !png(b"not-a-png"));
    assert!(!png(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\0"));
    assert!(!png(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\x10\x01\0\0\0\x01"));
    assert!(!png(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\x10\x01"));
    assert!(!png(b"\x89PNG\r\n\x1a\n\0\0\0\x0cIHDR\0\0\0\x01\0\0\0\x01"));
    assert!(!gif(bad_gif) && !gif(b"GIF89a\0\0\x01\0"));
    assert!(!jpg(b"\xff\xd8\xff\xc2\0\x07\x08\0\x01\x10\x01"));
    assert!(!jpg(b"\xff\xd8\xff\xc0\0\x07\x08\0\x01\0\0") && !jpg(b"\xff\xd8\xff\xda"));
    assert!(!webp(bad_webp) && !webp(b"RIFF\x11\0\0\0WEBPVP8L\x05\0\0\0\x2f\0\x10\0\0"));
    assert!(!webp(
        b"RIFF\x16\0\0\0WEBPVP8 \x0a\0\0\0\0\0\0\x9d\x01\x2a\x01\x10\x01\0"
    ));
    const PNG_4096X1: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\x10\0\0\0\0\x01\x08\0\0\0\0{J4\xa0\
        \0\0\0\x1aIDATx\xda\xed\xc1\x01\r\0\0\0\xc2\xa0\xf7Om\x0f\x07\x14\0\0\0po\x10\x01\0\x01\xb9z\x03<\0\0\0\0IEND\xaeB`\x82";
    const PNG_4097X1: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\x10\x01\0\0\0\x01\x08\0\0\0\0\x94\x88_\x9e\
        \0\0\0\x1aIDATx\xda\xed\xc1\x01\r\0\0\0\xc2\xa0\xf7Om\x0f\x07\x14\0\0\0\xf0o\x10\x02\0\x01\xa5\x8c\xa9\xbd\0\0\0\0IEND\xaeB`\x82";
    let res = |m: &str, b: &[u8]| {
        resolve_avatar_photo(&OverviewAvatar {
            image_mime: Some(m.into()),
            image_bytes: Some(Arc::from(b)),
            ..Default::default()
        })
    };
    let sz = res("image/png", PNG_4096X1).expect("4096x1").size(0);
    assert_eq!((i32::from(sz.width), i32::from(sz.height)), (256, 1));
    assert!(res("image/png", PNG_4097X1).is_none() && res("image/png", zero_png).is_none());
    assert!(res("image/gif", bad_gif).is_none() && res("image/webp", bad_webp).is_none());
}
