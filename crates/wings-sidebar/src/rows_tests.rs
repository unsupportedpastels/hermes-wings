use super::*;
use crate::model::SidebarContextMenu;
use std::collections::HashMap;

#[test]
fn standalone_branch_row_indents_without_left_connector_border() {
    let theme = Theme::dark();
    let branch = ChatRowModel {
        id: "b-1".into(),
        title: "Pinned branch".into(),
        relative_time: "5m".into(),
        is_branch_child: true,
        pinned: true,
        ..ChatRowModel::default()
    };
    let mut el = render_chat_row(&branch, &theme, |_, _, _| {});
    assert_eq!(el.style().border_color, Some(theme.transparent()));
    assert_ne!(el.style().border_color, Some(theme.sidebar_branch_arrow()));
    let widths = &el.style().border_widths;
    assert_eq!(widths.left, widths.top);
    assert_eq!(
        el.style().margin.left,
        Some(px(spacing::PORTAL_SIDEBAR_BRANCH_INDENT).into())
    );
    assert_eq!(
        el.style().min_size.height,
        Some(px(spacing::PORTAL_SIDEBAR_BRANCH_ROW).into())
    );
    let _ = el.into_any_element();

    let mut selected = branch.clone();
    selected.selected = true;
    let mut sel_el = render_chat_row(&selected, &theme, |_, _, _| {});
    assert_eq!(
        sel_el.style().background,
        Some(theme.sidebar_row_selected().into())
    );
    assert_eq!(
        sel_el.style().border_color,
        Some(theme.sidebar_row_selected_rule())
    );
    assert_eq!(sel_el.style().border_widths.top, Some(px(1.0).into()));
    assert_eq!(
        sel_el.style().box_shadow.as_deref().map(<[_]>::len),
        Some(2)
    );
    let _ = sel_el.into_any_element();

    let chat = ChatRowModel {
        id: "c-1".into(),
        title: "Regular chat".into(),
        ..ChatRowModel::default()
    };
    let handler: SidebarActionHandler = Rc::new(|_, _, _| {});
    let mut chat_el =
        render_chat_row_with_handler(&chat, "cluster-parent", 0, 0, false, &theme, &handler);
    assert_eq!(
        chat_el.style().min_size.height,
        Some(px(spacing::PORTAL_SIDEBAR_CHAT_ROW).into())
    );
    let mut pin_el = render_chat_row_with_handler(&chat, "pinned", 0, 0, false, &theme, &handler);
    assert_eq!(
        pin_el.style().min_size.height,
        Some(px(spacing::PORTAL_SIDEBAR_PIN_ROW).into())
    );
    let _ = (chat_el.into_any_element(), pin_el.into_any_element());

    let cluster = BranchClusterModel {
        parent: ChatRowModel {
            id: "p-1".into(),
            title: "Parent".into(),
            ..ChatRowModel::default()
        },
        children: vec![branch],
        expanded: true,
        nesting: HashMap::new(),
    };
    let _ = render_branch_cluster(&cluster, None, &theme, |_, _, _| {}).into_any_element();

    let project = ProjectRowModel {
        id: "proj-1".into(),
        name: "alpha".into(),
        count: 0,
        expanded: true,
        sessions: Vec::new(),
        ..ProjectRowModel::default()
    };
    let _ = render_project_row(&project, 0, &theme, |_, _, _| {}).into_any_element();

    for pinned in [false, true] {
        let menu = SidebarContextMenu {
            session_id: "b-1".into(),
            pinned,
            archived: false,
            anchor: point(px(100.0), px(150.0)),
        };
        let _ = render_context_menu(&menu, &Theme::light(), |_, _, _| {}).into_any_element();
        let _ = render_context_menu(&menu, &Theme::dark(), |_, _, _| {}).into_any_element();
    }
}

#[test]
fn context_menu_unread_toggle_and_per_agent_clusters_work() {
    use crate::agents::{
        AGENT_CARD_BORDER_PX, AGENT_TEXT_LINE_HEIGHT, render_agent_card, sort_agents_for_display,
    };
    use crate::model::AgentCardModel;
    use crate::model::SidebarState;
    use gpui::relative;

    let mut row = ChatRowModel {
        id: "s-1".into(),
        title: "Unread chat".into(),
        pinned: true,
        unread: true,
        dot_state: SessionDotState::Unread,
        ..ChatRowModel::default()
    };
    let mut state = SidebarState {
        pinned: vec![row.clone()],
        selected_agent: Some("primary-agent".into()),
        ..SidebarState::default()
    };
    row.id = "bot-1".into();
    row.pinned = false;
    state
        .agent_clusters
        .insert("bot-agent".into(), vec![BranchClusterModel::leaf(row)]);
    assert!(state.is_session_unread("s-1"));
    assert_eq!(state.visible_clusters_for("bot-agent", false).0.len(), 1);
    assert_eq!(state.visible_clusters_for("other", false).0.len(), 0);
    assert!(state.apply(SidebarAction::ToggleUnread("s-1".into())));
    assert!(!state.is_session_unread("s-1"));
    assert!(state.apply(SidebarAction::ToggleUnread("s-1".into())));
    assert!(state.is_session_unread("s-1"));

    let hermes = AgentCardModel {
        profile: "primary-agent".into(),
        display_name: "Hermes".into(),
        selected: true,
        ..AgentCardModel::default()
    };
    let atlas = AgentCardModel {
        profile: "bot-agent".into(),
        display_name: "Atlas".into(),
        ..AgentCardModel::default()
    };
    let scout = AgentCardModel {
        profile: "secondary-agent".into(),
        display_name: "Scout".into(),
        ..AgentCardModel::default()
    };
    let sorted = sort_agents_for_display(vec![&hermes, &scout, &atlas]);
    assert_eq!(
        sorted
            .iter()
            .map(|a| a.display_name.as_str())
            .collect::<Vec<_>>(),
        vec!["Atlas", "Hermes", "Scout"]
    );
    let mut card = render_agent_card(&hermes, 0, &Theme::dark(), |_, _, _| {});
    assert_eq!(
        card.style().padding.top,
        Some(px(spacing::PORTAL_SIDEBAR_AGENT_PAD_BLOCK - AGENT_CARD_BORDER_PX).into())
    );
    assert_eq!(
        card.style().padding.bottom,
        Some(px(spacing::PORTAL_SIDEBAR_AGENT_PAD_BLOCK - AGENT_CARD_BORDER_PX).into())
    );
    assert_eq!(AGENT_TEXT_LINE_HEIGHT, 1.2);
    let _ = (relative(AGENT_TEXT_LINE_HEIGHT), card.into_any_element());
    // 12 rows (32px) + 3 separators (9px) + padding (8px) + dark border (2px) = 421px.
    assert_eq!(12 * 32 + 3 * (4 + 1 + 4) + 8 + 2, 421);
}

#[test]
fn avatar_tiles_spinner_metrics_and_row_weights_match_portal() {
    use crate::avatar::{avatar_tile_colors, render_agent_avatar_tile};
    use crate::model::{AgentAvatarSpec, AgentCardModel};

    for theme in [Theme::dark(), Theme::light()] {
        assert_eq!(STATUS_SPINNER_PX, 11.0);
        assert_eq!(BACKGROUND_GLYPH_PX, 11.0);
        assert_eq!(
            status_indicator_color(StatusIndicatorKind::Spinner, &theme),
            Some(theme.text_brand())
        );
        assert_eq!(
            status_indicator_color(StatusIndicatorKind::BackgroundGlyph, &theme),
            Some(theme.text_brand())
        );
        assert!(render_status_indicator(StatusIndicatorKind::Spinner, &theme).is_some());
        assert!(render_status_indicator(StatusIndicatorKind::BackgroundGlyph, &theme).is_some());
        assert_eq!(
            status_caption_color(true, true, &theme),
            theme.status_warning()
        );
        assert_eq!(
            status_caption_color(false, true, &theme),
            theme.text_brand()
        );
        assert_eq!(
            status_caption_color(false, false, &theme),
            theme.sidebar_meta()
        );

        let unread = ChatRowModel {
            id: "u".into(),
            title: "Unread".into(),
            unread: true,
            dot_state: SessionDotState::Unread,
            ..ChatRowModel::default()
        };
        let (_, _, unread_ink, unread_weight) = chat_row_visual_style(&unread, "chat", &theme);
        assert_eq!(unread_ink, theme.sidebar_row_ink());
        assert_eq!(unread_weight, Theme::weight_regular());

        let working = ChatRowModel {
            id: "w".into(),
            title: "Working".into(),
            dot_state: SessionDotState::Working,
            ..ChatRowModel::default()
        };
        let (_, _, work_ink, work_weight) = chat_row_visual_style(&working, "chat", &theme);
        assert_eq!(work_ink, theme.sidebar_row_ink());
        assert_eq!(work_weight, Theme::weight_regular());

        let selected = ChatRowModel {
            id: "s".into(),
            title: "Selected".into(),
            selected: true,
            ..ChatRowModel::default()
        };
        assert_eq!(
            chat_row_visual_style(&selected, "chat", &theme).3,
            Theme::weight_semibold()
        );
        let idle = ChatRowModel {
            id: "i".into(),
            title: "Idle".into(),
            ..ChatRowModel::default()
        };
        let (_, _, idle_ink, idle_weight) = chat_row_visual_style(&idle, "chat", &theme);
        assert_eq!(idle_ink, theme.sidebar_chat_ink());
        assert_eq!(idle_weight, Theme::weight_regular());
    }

    let dark = Theme::dark();
    let card = AgentCardModel {
        profile: "scout".into(),
        display_name: "Scout".into(),
        ..AgentCardModel::default()
    };
    assert_eq!(
        avatar_tile_colors(&card, None, &dark),
        (
            dark.control(),
            dark.text_secondary(),
            Some(dark.border_hairline()),
        )
    );
    let yellow = AgentAvatarSpec {
        mask_id: Some("yellow".into()),
        emoji: Some("⚡".into()),
        ..AgentAvatarSpec::default()
    };
    assert_eq!(
        avatar_tile_colors(&card, Some(&yellow), &dark),
        (
            dark.color(colors::PORTAL_ORB_MASK_YELLOW),
            dark.color(colors::PORTAL_RAW_BLACK),
            Some(dark.color(colors::PORTAL_ORB_RING)),
        )
    );
    let violet = AgentAvatarSpec {
        icon_name: Some("terminal".into()),
        mask_id: Some("violet".into()),
        ..AgentAvatarSpec::default()
    };
    assert_eq!(
        avatar_tile_colors(&card, Some(&violet), &dark).1,
        dark.color(colors::PORTAL_RAW_PURE_WHITE)
    );
    let img_spec = AgentAvatarSpec {
        image_url: Some("data:image/png;base64,iVBORw==".into()),
        ..AgentAvatarSpec::default()
    };
    let mut tile = render_agent_avatar_tile(&card, Some(&yellow), &dark);
    assert_eq!(
        tile.style().size.width,
        Some(px(spacing::PORTAL_SIDEBAR_AGENT_AVATAR).into())
    );
    let _ = tile.into_any_element();
    let orb_spec = AgentAvatarSpec {
        mask_id: Some("orb:30:inv".into()),
        color_key: Some("cyan".into()),
        ..AgentAvatarSpec::default()
    };
    let mut orb_tile = render_agent_avatar_tile(&card, Some(&orb_spec), &dark);
    assert_eq!(
        orb_tile.style().size.width,
        Some(px(spacing::PORTAL_SIDEBAR_AGENT_AVATAR).into())
    );
    assert_eq!(
        orb_tile.style().background,
        Some(dark.color(colors::PORTAL_ORB_MASK_CYAN).into())
    );
    let _ = orb_tile.into_any_element();
    for spec in [
        None,
        Some(&violet),
        Some(&img_spec),
        Some(&AgentAvatarSpec::default()),
    ] {
        let _ = render_agent_avatar_tile(&card, spec, &dark).into_any_element();
    }
}

#[test]
fn agent_card_padding_subtitle_font_and_idle_border_match_portal() {
    use crate::agents::{
        AGENT_CARD_BORDER_PX, AGENT_TEXT_LINE_HEIGHT, render_agent_card, render_agent_subtitle,
    };
    use crate::model::AgentCardModel;
    use gpui::relative;
    use wings_ui::theme::FONT_BODY;

    let idle = AgentCardModel {
        profile: "scout".into(),
        display_name: "Scout".into(),
        active_chat_count: 3,
        ..AgentCardModel::default()
    };
    for theme in [Theme::dark(), Theme::light()] {
        let mut card = render_agent_card(&idle, 0, &theme, |_, _, _| {});
        // 519585b:portal-sidebar.css:1640-1648: outline is zero-layout; subtract 1px on all sides.
        assert_eq!(
            card.style().padding.top,
            Some(px(spacing::PORTAL_SIDEBAR_AGENT_PAD_BLOCK - AGENT_CARD_BORDER_PX).into())
        );
        assert_eq!(
            card.style().padding.bottom,
            Some(px(spacing::PORTAL_SIDEBAR_AGENT_PAD_BLOCK - AGENT_CARD_BORDER_PX).into())
        );
        assert_eq!(
            card.style().padding.left,
            Some(px(spacing::PORTAL_SIDEBAR_AGENT_PAD_START - AGENT_CARD_BORDER_PX).into())
        );
        assert_eq!(
            card.style().padding.right,
            Some(px(spacing::PORTAL_SIDEBAR_AGENT_PAD_END - 8.0 - AGENT_CARD_BORDER_PX).into())
        );
        assert_eq!(
            card.style().gap.width,
            Some(px(spacing::PORTAL_SIDEBAR_AGENT_GAP).into())
        );
        assert_eq!(
            card.style().border_widths.left,
            Some(px(AGENT_CARD_BORDER_PX).into())
        );
        assert_eq!(
            card.style().border_widths.right,
            Some(px(AGENT_CARD_BORDER_PX).into())
        );
        assert_eq!(
            card.style().border_color,
            Some(theme.token_color(
                "portal-sidebar-agent-rule",
                colors::PORTAL_SIDEBAR_AGENT_RULE
            ))
        );
        let _ = card.into_any_element();

        let sub_color = theme.token_color(
            "portal-sidebar-agent-subtitle",
            colors::PORTAL_SIDEBAR_AGENT_SUBTITLE,
        );
        let mut sub = render_agent_subtitle("scout".into(), idle.subtitle(), sub_color);
        // 519585b:portal-sidebar.css:9,1744,1768-1772: body font, no tabular-nums in card mode.
        assert_eq!(sub.style().text.font_family.as_deref(), Some(FONT_BODY));
        assert_eq!(sub.style().text.font_features, None);
        assert_eq!(
            sub.style().text.line_height,
            Some(relative(AGENT_TEXT_LINE_HEIGHT))
        );
        assert_eq!(
            sub.style().text.font_size,
            Some(px(font_size::PORTAL_SIDEBAR_CAPTION).into())
        );
        let _ = sub.into_any_element();
    }
}

#[test]
fn status_indicators_truncation_and_search_weight_match_portal() {
    use super::StatusIndicatorKind as Kind;
    use crate::chat_list_view::fold_button;
    use crate::{sidebar_states::show_more_row, view::render_search_row_label};

    let handler: SidebarActionHandler = Rc::new(|_, _, _| {});
    for theme in [Theme::dark(), Theme::light()] {
        for (dot_state, bg, want_kind, want_some) in [
            (SessionDotState::Working, false, Kind::Spinner, true),
            (SessionDotState::Stalled, false, Kind::Spinner, true),
            (
                SessionDotState::Delegating,
                false,
                Kind::BackgroundGlyph,
                true,
            ),
            (
                SessionDotState::Background,
                false,
                Kind::BackgroundGlyph,
                true,
            ),
            (SessionDotState::Idle, true, Kind::BackgroundGlyph, true),
            (
                SessionDotState::NeedsInput,
                false,
                Kind::NeedsInputDot,
                true,
            ),
            (SessionDotState::Unread, false, Kind::UnreadDot, true),
            (SessionDotState::Draft, false, Kind::DraftDot, true),
            (SessionDotState::Idle, false, Kind::None, false),
        ] {
            let row = ChatRowModel {
                id: format!("r-{dot_state:?}-{bg}"),
                title: "Row".into(),
                dot_state,
                is_background_job: bg,
                ..ChatRowModel::default()
            };
            assert_eq!(row.status_indicator(), want_kind);
            assert_eq!(
                render_status_indicator(want_kind, &theme).is_some(),
                want_some
            );
        }

        let mut toggle =
            render_branch_toggle(0, "p-1", "+3 more branches".into(), &theme, &handler);
        assert_eq!(toggle.style().min_size.width, Some(px(0.0).into()));
        assert_eq!(
            toggle.style().text.font_weight,
            Some(Theme::weight_regular())
        );
        let _ = toggle.into_any_element();

        let mut fold = fold_button("m".into(), "m", "Show", SidebarStyle::Cards, &theme);
        assert_eq!(fold.style().min_size.width, Some(px(0.0).into()));
        assert_eq!(fold.style().text.font_weight, Some(Theme::weight_regular()));
        let _ = fold.into_any_element();

        let id = ("sidebar-show-more", 0_usize).into();
        let mut more = show_more_row(id, Some(12), SidebarStyle::Cards, &theme, |_, _, _| {});
        assert_eq!(more.style().min_size.width, Some(px(0.0).into()));
        assert_eq!(more.style().text.font_weight, Some(Theme::weight_regular()));
        let _ = more.into_any_element();

        for (query, has_query) in [("", false), ("alpha", true)] {
            let mut label = render_search_row_label(query, has_query, &theme);
            assert_eq!(label.style().min_size.width, Some(px(0.0).into()));
            assert_eq!(
                label.style().text.font_weight,
                Some(Theme::weight_regular())
            );
            let _ = label.into_any_element();
        }
    }
}

#[test]
fn search_query_folds_case_unicode_separators_and_whitespace() {
    use crate::model::SidebarState;

    let mut state = SidebarState {
        pinned: vec![ChatRowModel {
            id: "chat-branch-01".into(),
            title: "Café-Élite Notes".into(),
            ..ChatRowModel::default()
        }],
        projects: vec![ProjectRowModel {
            id: "p-1".into(),
            name: "alpha-core".into(),
            count: 1,
            expanded: false,
            sessions: vec![ChatRowModel {
                id: "s-1".into(),
                title: "Qwen3.8 Flash".into(),
                ..ChatRowModel::default()
            }],
            ..ProjectRowModel::default()
        }],
        ..SidebarState::default()
    };
    assert!(state.pinned[0].matches_query("  CAFÉ_ÉLITE "));
    for q in ["café élite", "CAFÉ.ÉLITE", "chat  branch/01"] {
        state.search_query = q.into();
        assert_eq!(state.visible_pinned().len(), 1, "{q:?}");
    }
    for q in ["alpha core", "ALPHA_CORE", "qwen3-8 flash", "qwen3.8_flash"] {
        state.search_query = q.into();
        assert_eq!(state.visible_projects().len(), 1, "{q:?}");
    }
    state.search_query = "   \t ".into();
    assert_eq!(state.visible_pinned().len(), 1);
    assert!(!state.is_searching());
    for sep_only in ["---", "._/", " - / "] {
        state.search_query = sep_only.into();
        assert!(state.visible_pinned().is_empty(), "{sep_only:?}");
        assert!(state.visible_projects().is_empty(), "{sep_only:?}");
    }
}

#[test]
fn idle_row_mark_spacer_row_meta_project_metrics_and_head_align_match_portal() {
    use crate::view::render_sidebar_head;
    use gpui::{AlignItems, Rgba, TextAlign};

    // Item 1: every non-branch idle row keeps the 5px `.portal-row-mark` slot (15px with 10px gap).
    assert!(reserves_empty_row_mark(false, StatusIndicatorKind::None));
    assert!(!reserves_empty_row_mark(true, StatusIndicatorKind::None));
    for kind in [
        StatusIndicatorKind::Spinner,
        StatusIndicatorKind::NeedsInputDot,
        StatusIndicatorKind::UnreadDot,
        StatusIndicatorKind::BackgroundGlyph,
        StatusIndicatorKind::DraftDot,
    ] {
        assert!(!reserves_empty_row_mark(false, kind));
        assert!(!reserves_empty_row_mark(true, kind));
    }

    // Item 3: 14px (`0.875rem`) project icon, secondary fallback ink, 0.9 name opacity.
    assert_eq!(FOLDER_ICON_PX, 14.0);
    assert_eq!(PROJECT_NAME_OPACITY, 0.9);
    // Item 5: 6px (`0.375rem`) meta gap, 50% max-width, 24px (`1.5rem`) right-aligned `<time>`.
    assert_eq!(ROW_META_GAP_PX, 6.0);
    assert_eq!(ROW_META_TIME_MIN_W_PX, 24.0);
    assert_eq!(AGENT_ROW_META_MARGIN_START_PX, 16.0);
    assert!((ROW_META_TRACKING_PX - 0.12).abs() < 1e-6);

    let handler: SidebarActionHandler = Rc::new(|_, _, _| {});
    let idle_chat = ChatRowModel {
        id: "bot-chat-001".into(),
        title: "Screen status check".into(),
        relative_time: "2h".into(),
        ..ChatRowModel::default()
    };
    for theme in [Theme::dark(), Theme::light()] {
        for scope in ["pinned", "cluster-parent", "project-session", "chat"] {
            let _ = render_chat_row_with_handler(&idle_chat, scope, 0, 0, false, &theme, &handler)
                .into_any_element();
        }
        assert_eq!(project_row_icon_color(None, &theme), theme.text_secondary());
        let (got_c, want_c) = (
            project_row_name_color(&theme),
            theme.sidebar_row_ink().opacity(0.9),
        );
        assert!(got_c == want_c && (Rgba::from(got_c).a - 0.9).abs() < 0.01);
        let ag = Some("primary-agent");
        for (agent, time) in [(ag, "30m"), (ag, ""), (None, "30m")] {
            let mut m = render_row_meta(agent, time, "sidebar-row-group-meta".into(), &theme);
            assert_eq!(m.style().gap.width, Some(px(ROW_META_GAP_PX).into()));
            assert_eq!(m.style().max_size.width, Some(relative(0.5).into()));
            let _ = m.into_any_element();
        }
        let ell = Some(gpui::TextOverflow::Truncate("…".into()));
        let (mut a_el, mut p_el, mut t_el) = (
            render_row_meta_agent("primary-agent"),
            render_row_meta_pair("primary-agent", "30m"),
            render_row_meta_time("30m", &theme),
        );
        for s in [a_el.style(), p_el.style()] {
            assert_eq!(s.min_size.width, Some(px(0.0).into()));
            assert_eq!(s.text.white_space, Some(gpui::WhiteSpace::Nowrap));
            assert_eq!(s.text.text_overflow, ell);
        }
        assert_eq!(p_el.style().text.text_align, Some(TextAlign::Right));
        let ts = t_el.style();
        assert_eq!(ts.min_size.width, Some(px(ROW_META_TIME_MIN_W_PX).into()));
        assert_eq!(ts.text.text_align, Some(TextAlign::Right));
        let _ = (
            a_el.into_any_element(),
            p_el.into_any_element(),
            t_el.into_any_element(),
        );
        let (gp, gc) = (
            spacing::PORTAL_SIDEBAR_DOT_GAP,
            spacing::PORTAL_SIDEBAR_CHAT_DOT_GAP,
        );
        let (a, m8, m16) = (gpui::auto(), px(8.0).into(), px(16.0).into());
        for (s, br, gap, ml) in [
            ("pinned", false, gp, a),
            ("pinned", true, gp, a),
            ("cluster-parent", false, gc, m16),
            ("cluster-child", true, gc, m8),
            ("project-session", false, gc, m16),
        ] {
            let mut r = idle_chat.clone();
            r.is_branch_child = br;
            let mut el = render_chat_row_with_handler(&r, s, 0, 0, br, &theme, &handler);
            assert_eq!(el.style().gap.width, Some(px(gap).into()));
            let raw = render_row_meta(Some("primary-agent"), "25m", "g".into(), &theme);
            let mut m = apply_row_meta_margin(raw, s, br);
            assert_eq!(m.style().margin.left, Some(ml));
            assert_eq!(m.style().text.font_size, Some(px(12.0).into()));
            assert_eq!(m.style().text.line_height, Some(px(16.0).into()));
            let _ = (el.into_any_element(), m.into_any_element());
        }

        let mut st = crate::model::SidebarState::default();
        for search_open in [false, true] {
            st.search_open = search_open;
            let mut head = render_sidebar_head(&st, &theme, &handler);
            assert_eq!(head.style().align_items, Some(AlignItems::FlexStart));
            drop(head.into_any_element());
        }
    }
}

#[test]
fn project_row_icon_color_and_filter_preservation_match_desktop() {
    use crate::model::SidebarState;
    use gpui::Rgba;
    use wings_protocol::sidebar_model::{ActiveProjectSummary, PortalProject};

    let hex = |digits: &str| format!("#{digits}");
    let to_rgb = |c: Hsla| {
        let r = Rgba::from(c);
        (
            (r.r * 255.0).round() as u8,
            (r.g * 255.0).round() as u8,
            (r.b * 255.0).round() as u8,
            (r.a * 255.0).round() as u8,
        )
    };

    for (slug, want) in [
        // golden-state.json projects
        (Some("code"), Icon::Code),
        (Some("plug"), Icon::Plug),
        (Some("book"), Icon::BookOpen),
        (Some("wrench"), Icon::Tools),
        (Some("layout"), Icon::Layout),
        // all 28 curated PROJECT_ICONS slugs (project-appearance.tsx:14-43) + aliases
        (Some("book-open"), Icon::BookOpen),
        (Some("tools"), Icon::Tools),
        (Some("build"), Icon::Tools),
        (Some("  terminal  "), Icon::Terminal),
        (Some("folder-library"), Icon::Library),
        (Some("repo"), Icon::Notebook),
        (Some("rocket"), Icon::SendPlane),
        (Some("beaker"), Icon::TestTube),
        (Some("flame"), Icon::Fire),
        (Some("star-full"), Icon::StarFilled),
        (Some("heart"), Icon::Heart),
        (Some("zap"), Icon::Skills),
        (Some("target"), Icon::Target),
        (Some("lightbulb"), Icon::Lightbulb),
        (Some("device-desktop"), Icon::Monitor),
        (Some("device-mobile"), Icon::Smartphone),
        (Some("dashboard"), Icon::Grid2x22),
        (Some("globe"), Icon::Globe),
        (Some("broadcast"), Icon::Radio),
        (Some("cloud"), Icon::Cloud),
        (Some("database"), Icon::Database),
        (Some("package"), Icon::Package),
        (Some("organization"), Icon::Users),
        (Some("bug"), Icon::Bug),
        (Some("shield"), Icon::Shield),
        (Some("key"), Icon::Key),
        (Some("gift"), Icon::Gift),
        (Some("telescope"), Icon::Search),
        (Some("home"), Icon::Home),
        // fallbacks: default, unmapped codicon, case-sensitive miss, unknown, empty, None
        (Some("folder"), Icon::Folder),
        (Some("compass"), Icon::Folder),
        (Some("CODE"), Icon::Folder),
        (Some("nonexistent-glyph"), Icon::Folder),
        (Some("🎯"), Icon::Folder),
        (Some("   "), Icon::Folder),
        (None, Icon::Folder),
    ] {
        assert_eq!(project_row_icon(slug), want, "slug={slug:?}");
    }

    for theme in [Theme::dark(), Theme::light()] {
        for (raw, want_rgb) in [
            (hex("5e6ad2"), (94, 106, 210, 255)),
            (hex("2f9e44"), (47, 158, 68, 255)),
            (hex("e67700"), (230, 119, 0, 255)),
            (hex("ae3ec9"), (174, 62, 201, 255)),
            (hex("1c7ed6"), (28, 126, 214, 255)),
            (format!("  {}  ", hex("5E6AD2")), (94, 106, 210, 255)),
            (hex("f0a"), (255, 0, 170, 255)),
        ] {
            let got = project_row_icon_color(Some(&raw), &theme);
            assert_eq!(to_rgb(got), want_rgb, "raw={raw:?}");
        }
        let swatch = project_row_icon_color(Some("hsl(210 68% 58%)"), &theme);
        assert_eq!(to_rgb(swatch), (75, 148, 221, 255));
        assert_eq!(
            swatch,
            project_row_icon_color(Some("HSL(-150, 68%, 58%)"), &theme)
        );
        let red_swatch = project_row_icon_color(Some("hsl(0 68% 58%)"), &theme);
        assert_ne!(red_swatch, theme.text_secondary());
        assert_eq!(
            red_swatch,
            project_row_icon_color(Some("hsl(360 68% 58%)"), &theme)
        );
        let fallback = theme.text_secondary();
        for bad in [
            "",
            "   ",
            "5e6ad2",
            &hex("12"),
            &hex("12345"),
            &hex("12345678"),
            &hex("gggggg"),
            &hex("+56ad2"),
            "hsl(0 150% 50%)",
            "hsl(0 -1% 50%)",
            "hsl(0, 50% 50%)",
            "hsl(0,,50%,50%)",
            "hsl(NaN 50% 50%)",
            "hsl(inf 50% 50%)",
            "hsl(0 50 50%)",
            "not-a-color",
        ] {
            assert_eq!(
                project_row_icon_color(Some(bad), &theme),
                fallback,
                "bad={bad:?}"
            );
        }
    }

    let color = hex("5e6ad2");
    let summary = ActiveProjectSummary {
        project: PortalProject {
            id: "proj-alpha".into(),
            name: "alpha-core".into(),
            icon: Some("code".into()),
            color: Some(color.clone()),
            ..PortalProject::default()
        },
        visible_count: 2,
    };
    let row = ProjectRowModel::from_summary(
        &summary,
        false,
        vec![ChatRowModel {
            id: "s-1".into(),
            title: "Unique needle chat".into(),
            ..ChatRowModel::default()
        }],
    );
    assert_eq!(row.icon.as_deref(), Some("code"));
    assert_eq!(row.color.as_deref(), Some(color.as_str()));
    let _ = render_project_row(&row, 0, &Theme::dark(), |_, _, _| {}).into_any_element();

    let mut state = SidebarState {
        projects: vec![row],
        ..SidebarState::default()
    };
    for q in ["", "alpha", "needle"] {
        state.search_query = q.into();
        let vis = state.visible_projects();
        assert_eq!(vis.len(), 1, "query={q:?}");
        assert_eq!(vis[0].icon.as_deref(), Some("code"), "query={q:?}");
        assert_eq!(vis[0].color.as_deref(), Some(color.as_str()), "query={q:?}");
    }
}
