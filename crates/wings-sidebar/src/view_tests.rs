use super::*;
use crate::model::{
    AgentCardModel, BranchClusterModel, ChatRowModel, ProjectRowModel, SessionDotState,
    SidebarContextMenu,
};
use crate::pinned_extras::PINNED_MAX_HEIGHT_FRACTION;
use gpui::{IntoElement, Rgba, point, px};
use std::collections::HashMap;

fn chat(id: &str, title: &str, time: &str) -> ChatRowModel {
    ChatRowModel {
        id: id.into(),
        title: title.into(),
        relative_time: time.into(),
        ..ChatRowModel::default()
    }
}

fn full_fixture() -> SidebarState {
    let counts = [
        ("alpha", 8),
        ("beta", 10),
        ("gamma", 8),
        ("delta", 1),
        ("epsilon", 2),
    ];
    let projects = counts
        .into_iter()
        .enumerate()
        .map(|(idx, (name, count))| ProjectRowModel {
            id: format!("proj-{idx}"),
            name: name.into(),
            count,
            expanded: idx == 0,
            sessions: if idx == 0 {
                vec![chat("proj-s-0", "Token audit", "14m")]
            } else {
                Vec::new()
            },
            ..ProjectRowModel::default()
        })
        .collect();

    let pinned = (0..8)
        .map(|idx| {
            let unread = idx == 4;
            ChatRowModel {
                dot_state: if unread {
                    SessionDotState::Unread
                } else {
                    SessionDotState::Idle
                },
                unread,
                pinned: true,
                is_branch_child: idx < 3,
                selected: idx == 0,
                ..chat(
                    &format!("pin-{idx}"),
                    &format!("Pinned thread {idx}"),
                    &format!("{}h", idx + 1),
                )
            }
        })
        .collect();

    let working_branch = ChatRowModel {
        dot_state: SessionDotState::Working,
        is_branch_child: true,
        status_label: Some("Working".into()),
        ..chat("branch-live", "Streaming patch verification", "1m")
    };
    let bg_job = ChatRowModel {
        dot_state: SessionDotState::Background,
        is_background_job: true,
        ..chat("chat-bg", "Nightly index refresh", "11h")
    };
    let clusters = vec![
        BranchClusterModel::leaf(chat("chat-1", "Recent chat one", "3m")),
        BranchClusterModel::leaf(bg_job),
        BranchClusterModel::leaf(chat("chat-3", "Recent chat three", "2h")),
        BranchClusterModel {
            parent: chat("chat-parent", "Older parent thread", "2d"),
            children: vec![working_branch],
            expanded: false,
            nesting: HashMap::new(),
        },
        BranchClusterModel::leaf(chat("chat-hidden", "Folded older thread", "5d")),
    ];

    SidebarState {
        host_label: Some("local-gateway".into()),
        agents: vec![
            AgentCardModel {
                profile: "default".into(),
                display_name: "Hermes".into(),
                project_count: 5,
                active_chat_count: 138,
                selected: true,
                dot_state: SessionDotState::Working,
                is_bot: false,
            },
            AgentCardModel {
                profile: "reviewer".into(),
                display_name: "Reviewer".into(),
                project_count: 0,
                active_chat_count: 2,
                selected: false,
                dot_state: SessionDotState::NeedsInput,
                is_bot: true,
            },
        ],
        selected_agent: Some("default".into()),
        projects,
        pinned,
        clusters,
        context_menu: Some(SidebarContextMenu {
            session_id: "pin-0".into(),
            pinned: true,
            archived: false,
            anchor: point(px(180.0), px(220.0)),
        }),
        ..SidebarState::default()
    }
}

#[test]
fn renders_full_sidebar_in_dark_and_light_themes() {
    let state = full_fixture();
    assert_eq!(state.agents[0].subtitle(), "5 projects · 138 chats");
    assert_eq!(state.agents[1].subtitle(), "2 chats");
    assert!(!state.agents[1].shows_running_arc());
    assert_eq!(
        state.projects.iter().map(|p| p.count).collect::<Vec<_>>(),
        vec![8, 10, 8, 1, 2]
    );
    assert_eq!(state.pinned.len(), 8);
    assert_eq!(state.pinned.iter().filter(|r| r.is_branch_child).count(), 3);
    assert_eq!(state.pinned.iter().filter(|r| r.unread).count(), 1);
    let (vis_clusters, hidden) = state.visible_clusters();
    assert_eq!(vis_clusters.len(), 4);
    assert_eq!(hidden, 1);

    for theme in [Theme::dark(), Theme::light()] {
        let mut root = render_sidebar(&state, &theme, |_, _, _| {});
        let bg = sidebar_background(&theme);
        let ground = crate::panel_grain::ground(&theme);
        assert_eq!(root.style().background, Some(ground.into()));
        if theme.is_dark() {
            let bg_rgb = Rgba::from(bg);
            let stage_rgb = Rgba::from(theme.stage());
            assert!(bg_rgb.r > stage_rgb.r && bg_rgb.g > stage_rgb.g && bg_rgb.b > stage_rgb.b);
        } else {
            let expected = theme
                .canvas()
                .blend(theme.sidebar_panel_background())
                .blend(
                    theme
                        .color(colors::PORTAL_RAW_FLOATING_DARK)
                        .opacity(PORTAL_LIGHT_PANEL_GRAIN_ALPHA),
                );
            assert_eq!(bg, expected);
            let bg_rgb = Rgba::from(bg);
            let stage_rgb = Rgba::from(theme.stage());
            assert!(bg_rgb.r > stage_rgb.r && bg_rgb.g > stage_rgb.g && bg_rgb.b > stage_rgb.b);
        }
        let _ = root.into_any_element();
    }
}

#[test]
fn renders_empty_and_toggled_search_swap_cleanly() {
    let handler: SidebarActionHandler = Rc::new(|_, _, _| {});
    let dark = Theme::dark();
    let mut empty = SidebarState {
        busy_label: Some("Syncing chats…".into()),
        ..SidebarState::default()
    };

    let mut toggle = render_search_toggle(false, &dark, &handler);
    assert_eq!(
        toggle.style().size.width,
        Some(px(spacing::PORTAL_SIDEBAR_SEARCH_BUTTON).into())
    );
    assert_eq!(
        toggle.style().size.height,
        Some(px(spacing::PORTAL_SIDEBAR_SEARCH_BUTTON).into())
    );
    assert_eq!(
        toggle.style().background,
        Some(dark.sidebar_action().into())
    );
    let mut active_toggle = render_search_toggle(true, &dark, &handler);
    assert_eq!(
        active_toggle.style().background,
        Some(dark.sidebar_press().into())
    );

    let mut pinned = render_pinned_section(&[chat("p", "Pin", "1m")], false, &dark, &handler);
    assert_eq!(
        pinned.style().max_size.height,
        Some(relative(PINNED_MAX_HEIGHT_FRACTION).into())
    );
    let _ = (
        toggle.into_any_element(),
        active_toggle.into_any_element(),
        pinned.into_any_element(),
    );

    let mut slot = render_action_slot(&empty, &dark, &handler);
    assert_eq!(
        slot.style().size.height,
        Some(px(spacing::PORTAL_ROW_PANEL).into())
    );
    assert_eq!(slot.style().border_widths.top, None);
    let _ = (
        slot.into_any_element(),
        render_sidebar(&empty, &dark, |_, _, _| {}).into_any_element(),
    );

    assert!(empty.apply(SidebarAction::ToggleSearch));
    let mut search_slot = render_action_slot(&empty, &dark, &handler);
    assert_eq!(
        search_slot.style().size.height,
        Some(px(spacing::PORTAL_ROW_PANEL).into())
    );
    assert_eq!(search_slot.style().border_widths.top, Some(px(2.0).into()));
    let _ = search_slot.into_any_element();

    empty.search_query = "nonexistent".into();
    assert_eq!(
        search_clear_action(&empty.search_query),
        SidebarAction::SetSearch(String::new())
    );
    assert_eq!(search_clear_action(""), SidebarAction::ToggleSearch);
    let _ = render_sidebar(&empty, &Theme::light(), |_, _, _| {}).into_any_element();
    assert!(empty.apply(SidebarAction::ToggleSearch));
    assert!(!empty.is_search_visible() && empty.search_query.is_empty());
}

#[test]
fn custom_skins_skip_sidebar_noise_lift_and_indigo_agent_tints() {
    use crate::agents::{agent_card_gradient, agent_card_gradient_stops_for, render_agent_card};
    use wings_ui::ThemeSkin;

    let assert_neutral = |label: &str, color: Hsla| {
        let rgb = Rgba::from(color);
        assert!(
            (rgb.r - rgb.b).abs() <= 0.02,
            "{label} leaked tint: r={} g={} b={} a={}",
            rgb.r,
            rgb.g,
            rgb.b,
            rgb.a
        );
    };

    let portal_dark = Theme::dark();
    let portal_light = Theme::light();
    let expected_portal_bg = portal_dark
        .canvas()
        .blend(portal_dark.sidebar_panel_background())
        .blend(
            portal_dark
                .color(colors::PORTAL_RAW_BLACK)
                .opacity(PORTAL_DARK_PANEL_BASE_SHADE_ALPHA),
        )
        .blend(
            portal_dark
                .color(colors::PORTAL_RAW_BLUE)
                .opacity(PORTAL_DARK_PANEL_BASE_TINT_ALPHA),
        )
        .blend(
            portal_dark
                .color(colors::PORTAL_RAW_PURE_WHITE)
                .opacity(PORTAL_DARK_PANEL_GRAIN_ALPHA),
        );
    assert_eq!(sidebar_background(&portal_dark), expected_portal_bg);
    let expected_portal_light_bg = portal_light
        .canvas()
        .blend(portal_light.sidebar_panel_background())
        .blend(
            portal_light
                .color(colors::PORTAL_RAW_FLOATING_DARK)
                .opacity(PORTAL_LIGHT_PANEL_GRAIN_ALPHA),
        );
    assert_eq!(sidebar_background(&portal_light), expected_portal_light_bg);

    let idle = AgentCardModel {
        profile: "idle".into(),
        display_name: "Idle".into(),
        selected: false,
        is_bot: false,
        ..AgentCardModel::default()
    };
    let selected = AgentCardModel {
        profile: "default".into(),
        display_name: "Hermes".into(),
        selected: true,
        is_bot: false,
        ..AgentCardModel::default()
    };
    let bot_selected = AgentCardModel {
        profile: "ops".into(),
        display_name: "Ops".into(),
        selected: true,
        is_bot: true,
        ..AgentCardModel::default()
    };
    let state = full_fixture();
    let mut portal_card = render_agent_card(&selected, 0, &portal_dark, |_, _, _| {});
    assert_eq!(
        portal_card.style().box_shadow.as_deref().map(<[_]>::len),
        Some(2)
    );
    let _ = portal_card.into_any_element();

    for skin in [ThemeSkin::Noir, ThemeSkin::Mono] {
        let dark = Theme::dark().with_skin(skin);
        let light = Theme::light().with_skin(skin);

        let dark_bg = sidebar_background(&dark);
        assert_eq!(dark_bg, dark.sidebar_panel_background());
        assert_ne!(dark_bg, expected_portal_bg);
        assert_neutral("sidebar dark bg", dark_bg);
        assert_eq!(sidebar_background(&light), light.sidebar_panel_background());
        assert_neutral("sidebar light bg", sidebar_background(&light));

        for theme in [dark, light] {
            let hover = Some(theme.token_color(
                "portal-sidebar-agent-hover",
                colors::PORTAL_SIDEBAR_AGENT_HOVER,
            ));
            for (agent, expected_rule) in [
                (
                    &idle,
                    theme.token_color(
                        "portal-sidebar-agent-rule",
                        colors::PORTAL_SIDEBAR_AGENT_RULE,
                    ),
                ),
                (
                    &selected,
                    theme.token_color(
                        "portal-sidebar-agent-rule-open",
                        colors::PORTAL_SIDEBAR_AGENT_RULE_OPEN,
                    ),
                ),
                (
                    &bot_selected,
                    theme.token_color(
                        "portal-sidebar-agent-rule-bot",
                        colors::PORTAL_SIDEBAR_AGENT_RULE_BOT,
                    ),
                ),
            ] {
                let (angle, from, to) =
                    agent_card_gradient_stops_for(agent, agent.is_bot, &theme, None);
                assert_eq!(angle, 180.0);
                assert_eq!(from, to);
                assert_neutral("agent card fill", from);
                if theme.is_dark() {
                    assert_ne!(
                        agent_card_gradient(agent, &theme, None),
                        agent_card_gradient(agent, &portal_dark, None)
                    );
                }
                let (_, hover_from, hover_to) =
                    agent_card_gradient_stops_for(agent, agent.is_bot, &theme, hover);
                assert_eq!(hover_from, hover_to);
                assert_neutral("agent card hover fill", hover_from);

                let mut card = render_agent_card(agent, 0, &theme, |_, _, _| {});
                assert_eq!(card.style().border_color, Some(expected_rule));
                assert_neutral("agent card border", expected_rule);
                if theme.is_dark() {
                    let shadows = card
                        .style()
                        .box_shadow
                        .as_deref()
                        .expect("dark custom-skin agent card keeps drop shadow");
                    assert_eq!(shadows.len(), 1);
                    assert!(!shadows[0].inset);
                    assert_neutral("agent card drop shadow", shadows[0].color);
                } else {
                    assert_eq!(card.style().box_shadow, None);
                }
                let _ = card.into_any_element();
            }

            let noop: SidebarActionHandler = Rc::new(|_, _, _| {});
            let mut sel_row = render_chat_row_with_handler(
                &state.pinned[0],
                "pinned",
                0,
                0,
                false,
                &theme,
                &noop,
            );
            assert_eq!(sel_row.style().box_shadow, None);
            assert_eq!(
                sel_row.style().background,
                Some(theme.sidebar_row_selected().into())
            );
            assert_neutral("selected row bg", theme.sidebar_row_selected());
            assert_neutral("selected row border", sel_row.style().border_color.unwrap());
            let _ = sel_row.into_any_element();

            let _ = render_sidebar(&state, &theme, |_, _, _| {}).into_any_element();
        }
    }
}

#[test]
fn pinned_branch_rows_preserve_parent_session_id_and_group_cleanly() {
    let pin = |id: &str, parent: Option<&str>| ChatRowModel {
        pinned: true,
        is_branch_child: parent.is_some(),
        parent_session_id: parent.map(str::to_owned),
        ..chat(id, id, "1h")
    };
    let rows = vec![
        pin("p1", None),
        pin("p2", None),
        pin("b1", Some("p1")),
        pin("b2", Some("b1")),
        pin("self", Some("self")),
        pin("c1", Some("c2")),
        pin("c2", Some("c1")),
    ];
    let summary: Vec<_> = group_pinned_rows(&rows)
        .into_iter()
        .map(|(r, cs)| {
            (
                r.id.as_str(),
                cs.into_iter().map(|(c, d)| (c.id.as_str(), d)).collect(),
            )
        })
        .collect::<Vec<(&str, Vec<_>)>>();
    assert_eq!(
        summary,
        vec![
            ("p1", vec![("b1", 0), ("b2", 1)]),
            ("p2", vec![]),
            ("self", vec![]),
            ("c1", vec![("c2", 0)]),
        ]
    );
    let state = SidebarState {
        pinned: rows,
        ..SidebarState::default()
    };
    let _ = render_sidebar(&state, &Theme::dark(), |_, _, _| {}).into_any_element();
}

#[test]
fn row_meta_reuses_shared_font_body_constant() {
    use crate::rows::{apply_row_meta_margin, render_row_meta, tabular_nums};
    use wings_ui::theme::FONT_BODY;

    // 519585b:portal-sidebar.css:9,1032,1034: `--portal-sidebar-meta-font: var(--portal-font-body)`
    // with `font-variant-numeric: tabular-nums`.
    assert_eq!(FONT_BODY, "Wings Sans");
    let expected_features = tabular_nums();
    assert_eq!(expected_features.tag_value_list(), [("tnum".to_owned(), 1)]);
    let theme = Theme::dark();
    for (pinned_meta, scope, is_branch, want_ml) in [
        (None, "cluster-parent", false, px(16.0).into()),
        (Some("Hermes"), "pinned", false, gpui::auto()),
        (Some("Hermes"), "cluster-child", true, px(8.0).into()),
    ] {
        let mut meta = render_row_meta(pinned_meta, "30m", "sidebar-row-group-test".into(), &theme);
        assert_eq!(meta.style().text.font_family.as_deref(), Some(FONT_BODY));
        assert_eq!(
            meta.style().text.font_features.as_ref(),
            Some(&expected_features)
        );
        assert_eq!(meta.style().margin.left, None);
        let mut positioned = apply_row_meta_margin(meta, scope, is_branch);
        assert_eq!(positioned.style().margin.left, Some(want_ml));
        let _ = positioned.into_any_element();
    }
    let mut pill = render_section_count_pill(3, &theme).ml_auto();
    assert_eq!(pill.style().margin.left, Some(gpui::auto()));
    assert_eq!(pill.style().text.line_height, Some(relative(1.2)));
    assert_eq!(
        pill.style().text.font_features.as_ref(),
        Some(&expected_features)
    );
    let _ = pill.into_any_element();
}

#[test]
fn pinned_row_metrics_and_sections_container_match_portal_spec() {
    use crate::rows::{ROW_BORDER_PX, chat_row_inline_padding};

    assert_eq!(ROW_BORDER_PX, 1.0);
    assert_eq!(
        chat_row_inline_padding("pinned", false, 0),
        (
            spacing::PORTAL_SIDEBAR_BLEED - ROW_BORDER_PX,
            spacing::PORTAL_SIDEBAR_BLEED - ROW_BORDER_PX,
        )
    );
    assert_eq!(
        chat_row_inline_padding("pinned", true, 0),
        (
            spacing::PORTAL_SIDEBAR_BRANCH_PAD - ROW_BORDER_PX,
            spacing::PORTAL_SIDEBAR_BRANCH_PAD - ROW_BORDER_PX,
        )
    );
    assert_eq!(
        chat_row_inline_padding("cluster-parent", false, 0),
        (
            spacing::PORTAL_SIDEBAR_CHAT_START - ROW_BORDER_PX,
            spacing::PORTAL_SIDEBAR_CHAT_END - ROW_BORDER_PX,
        )
    );

    let theme = Theme::dark();
    let handler: SidebarActionHandler = Rc::new(|_, _, _| {});
    let mut pin = chat("pin-1", "Pinned thread", "30m");
    pin.pinned = true;
    let mut pin_el = render_chat_row_with_handler(&pin, "pinned", 0, 0, false, &theme, &handler);
    assert_eq!(pin_el.style().padding.left, Some(px(11.0).into()));
    assert_eq!(pin_el.style().padding.right, Some(px(11.0).into()));
    assert_eq!(pin_el.style().border_widths.left, Some(px(1.0).into()));
    assert_eq!(pin_el.style().border_widths.right, Some(px(1.0).into()));
    assert_eq!(
        pin_el.style().min_size.height,
        Some(px(spacing::PORTAL_SIDEBAR_PIN_ROW).into())
    );
    assert_eq!(
        pin_el.style().corner_radii.top_left,
        Some(px(radius::PORTAL_SIDEBAR_CHAT_RADIUS).into())
    );
    let _ = pin_el.into_any_element();

    let mut branch = chat("pin-b-1", "Pinned branch", "30m");
    branch.pinned = true;
    branch.is_branch_child = true;
    let mut branch_el =
        render_chat_row_with_handler(&branch, "pinned", 1, 0, true, &theme, &handler);
    assert_eq!(branch_el.style().padding.left, Some(px(9.0).into()));
    assert_eq!(branch_el.style().padding.right, Some(px(9.0).into()));
    assert_eq!(
        branch_el.style().min_size.height,
        Some(px(spacing::PORTAL_SIDEBAR_BRANCH_ROW).into())
    );
    let _ = branch_el.into_any_element();

    // `.portal-sidebar-sections` has zero bottom padding so `max_h(relative(0.45))` resolves to
    // 319.5px (not 310.5px) against the 710px remaining height at 1440x900.
    let mut sections = sidebar_sections_container();
    assert_eq!(sections.style().padding.bottom, None);
    assert_eq!(
        sections.style().padding.left,
        Some(px(spacing::PORTAL_SIDEBAR_GUTTER).into())
    );
    assert_eq!(
        sections.style().padding.right,
        Some(px(spacing::PORTAL_SIDEBAR_GUTTER).into())
    );
    assert_eq!(
        sections.style().gap.height,
        Some(px(spacing::PORTAL_SIDEBAR_SECTION_GAP).into())
    );
    let _ = sections.into_any_element();

    assert_eq!(710.0 * PINNED_MAX_HEIGHT_FRACTION, 319.5);
    let mut collapsed = render_pinned_section(&[pin], true, &theme, &handler);
    assert_eq!(collapsed.style().max_size.height, None);
    let _ = collapsed.into_any_element();

    let mut root = render_sidebar(&SidebarState::default(), &theme, |_, _, _| {});
    assert_eq!(root.style().size.width, Some(relative(1.0).into()));
    assert_eq!(root.style().min_size.width, Some(px(0.0).into()));
    let _ = root.into_any_element();
}

#[test]
fn from_pinned_preserves_resolved_parent_session_id() {
    use wings_protocol::sidebar_model::{PinnedEntry, SidebarSession};

    let session = SidebarSession {
        id: "b-fork".into(),
        title: Some("Forked pin".into()),
        pinned: true,
        branched_from: Some("p-root".into()),
        ..SidebarSession::default()
    };
    let entry = PinnedEntry {
        session,
        is_branch_child: true,
        parent_session_id: Some("p-root".into()),
        source: "desktop".into(),
        connection_id: None,
        profile: "primary-agent".into(),
        unread: false,
        dot_state: SessionDotState::Idle,
    };
    let row = ChatRowModel::from_pinned(&entry, "5m", false);
    assert!(row.pinned && row.is_branch_child);
    assert_eq!(row.parent_session_id.as_deref(), Some("p-root"));
}

fn rgba_u8(color: Hsla) -> (u8, u8, u8, u8) {
    let rgba = Rgba::from(color);
    let to_byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    (
        to_byte(rgba.r),
        to_byte(rgba.g),
        to_byte(rgba.b),
        to_byte(rgba.a),
    )
}

#[test]
fn sidebar_and_machine_card_match_exact_8bit_rgbs_across_skins() {
    use crate::agents::{machine_card_container, render_agents_section, sidebar_machine_fill};

    let c = |label: &str, theme: Theme, v: [u8; 9]| {
        let bg = sidebar_background(&theme);
        let fill = sidebar_machine_fill(&theme);
        assert_eq!(rgba_u8(bg), (v[0], v[1], v[2], 255), "{label} bg");
        assert_eq!(rgba_u8(fill), (v[3], v[4], v[5], 5), "{label} fill");
        assert_eq!(rgba_u8(bg.blend(fill)), (v[6], v[7], v[8], 255), "{label}");
        let mut card = machine_card_container(&theme);
        assert_eq!(card.style().background, Some(fill.into()), "{label} bg");
        assert_eq!(card.style().size.width, None, "{label} omits w_full");
        let neg_pad = px(-spacing::PORTAL_SIDEBAR_MACHINE_PAD).into();
        let pad = px(spacing::PORTAL_SIDEBAR_MACHINE_PAD).into();
        let rad = px(radius::PORTAL_SIDEBAR_MACHINE_RADIUS).into();
        assert_eq!(card.style().margin.left, Some(neg_pad), "{label} ml");
        assert_eq!(card.style().margin.right, Some(neg_pad), "{label} mr");
        assert_eq!(card.style().padding.left, Some(pad), "{label} pl");
        assert_eq!(card.style().padding.right, Some(pad), "{label} pr");
        assert_eq!(card.style().padding.bottom, Some(pad), "{label} pb");
        assert_eq!(card.style().corner_radii.top_left, Some(rad), "{label} r");
        let _ = card.into_any_element();
    };
    c(
        "portal-dark",
        Theme::dark(),
        [16, 16, 28, 242, 242, 242, 21, 21, 32],
    );
    c(
        "portal-light",
        Theme::light(),
        [252, 252, 252, 23, 23, 25, 248, 248, 248],
    );
    c(
        "noir-dark",
        Theme::noir_dark(),
        [9, 9, 11, 245, 245, 245, 14, 14, 16],
    );
    c(
        "noir-light",
        Theme::noir_light(),
        [244, 244, 244, 24, 24, 24, 240, 240, 240],
    );
    c(
        "mono-dark",
        Theme::mono_dark(),
        [10, 10, 10, 234, 234, 234, 14, 14, 14],
    );
    c(
        "mono-light",
        Theme::mono_light(),
        [245, 245, 245, 22, 22, 22, 241, 241, 241],
    );

    // Verify agents section renders cleanly with host wrapper, without host wrapper, and collapsed.
    let mut state = full_fixture();
    let _ = render_agents_section(&state, &Theme::noir_dark(), |_, _, _| {}).into_any_element();
    state.gateway_collapsed = true;
    let _ = render_agents_section(&state, &Theme::noir_dark(), |_, _, _| {}).into_any_element();
    state.gateway_collapsed = false;
    state.collapsed_sections.insert(SidebarSection::Agents);
    let _ = render_agents_section(&state, &Theme::mono_dark(), |_, _, _| {}).into_any_element();
    state.host_label = Some("   ".into());
    let _ = render_agents_section(&state, &Theme::light(), |_, _, _| {}).into_any_element();
}

#[test]
fn unread_dot_uses_text_primary_across_skins_and_modes() {
    use crate::model::StatusIndicatorKind;
    use crate::rows::{render_status_indicator, status_indicator_color};

    let cases = [
        ("portal-dark", Theme::dark(), (242, 242, 242, 255)),
        ("portal-light", Theme::light(), (23, 23, 25, 255)),
        ("noir-dark", Theme::noir_dark(), (245, 245, 245, 255)),
        ("noir-light", Theme::noir_light(), (24, 24, 24, 255)),
        ("mono-dark", Theme::mono_dark(), (234, 234, 234, 255)),
        ("mono-light", Theme::mono_light(), (22, 22, 22, 255)),
    ];
    for (label, theme, want_rgba) in cases {
        let color = status_indicator_color(StatusIndicatorKind::UnreadDot, &theme)
            .expect("unread dot must resolve a color");
        assert_eq!(color, theme.text_primary(), "{label} unread dot token");
        assert_ne!(
            color,
            theme.brand(),
            "{label} unread dot must not use brand"
        );
        assert_eq!(rgba_u8(color), want_rgba, "{label} unread dot rgba");
        assert!(render_status_indicator(StatusIndicatorKind::UnreadDot, &theme).is_some());
        assert_eq!(
            status_indicator_color(StatusIndicatorKind::None, &theme),
            None
        );
        assert!(render_status_indicator(StatusIndicatorKind::None, &theme).is_none());
    }
}

#[path = "view_status_tests.rs"]
mod status_tests;
