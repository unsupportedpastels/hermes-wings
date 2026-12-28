use gpui::{Bounds, IntoElement, Keystroke, Modifiers, Styled, point, px, relative, size};
use wings_i18n::generated::strings;
use wings_tokens::generated::{font_size, radius, spacing};
use wings_ui::theme::FONT_MONO;
use wings_ui::{Theme, ThemeSkin};

use super::*;
use crate::model::{
    AgentCardModel, FleetAgentRow, FleetMachineGroup, SidebarAction, SidebarState, action_handler,
};

fn make_agent(profile: &str, display_name: &str, selected: bool) -> AgentCardModel {
    AgentCardModel {
        profile: profile.to_owned(),
        display_name: display_name.to_owned(),
        selected,
        ..AgentCardModel::default()
    }
}

fn rect(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
    Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
}

#[test]
fn native_shortcut_keys_match_desktop_platform_defaults_and_compactness() {
    assert_eq!(new_chat_shortcut_keys(true), ["⌘", "N"]);
    assert_eq!(new_chat_shortcut_keys(false), ["CTRL", "N"]);
    assert_ne!(new_chat_shortcut_keys(false), ["ALT", "N"]);

    assert!(is_compact_key("⌘"));
    assert!(is_compact_key("N"));
    assert!(!is_compact_key("CTRL"));
    assert!(!is_compact_key(""));
}

#[test]
fn sidebar_keycaps_match_portal_css_across_modes_and_skins() {
    for base in [Theme::dark(), Theme::light()] {
        for skin in [ThemeSkin::Portal, ThemeSkin::Noir, ThemeSkin::Mono] {
            let theme = base.with_skin(skin);

            let mut compact = render_sidebar_keycap("N", &theme);
            assert_eq!(compact.style().min_size.width, Some(px(20.0).into()));
            assert_eq!(compact.style().size.width, Some(px(22.0).into()));
            assert_eq!(compact.style().size.height, Some(px(20.0).into()));
            assert_eq!(compact.style().padding.left, Some(px(4.0).into()));
            assert_eq!(compact.style().padding.right, Some(px(4.0).into()));
            assert_eq!(compact.style().border_widths.top, None);
            assert_eq!(compact.style().box_shadow, None);
            assert_eq!(
                compact.style().corner_radii.top_left,
                Some(px(radius::PORTAL_RADIUS_CONTROL).into())
            );
            assert_eq!(
                compact.style().background,
                Some(theme.sidebar_action_key().into())
            );
            assert_eq!(compact.style().text.color, Some(theme.keycap_ink()));
            assert_eq!(compact.style().text.font_family.as_deref(), Some(FONT_MONO));
            assert_eq!(
                compact.style().text.font_size,
                Some(px(font_size::PORTAL_TYPE_MICRO_SIZE).into())
            );
            assert_eq!(compact.style().text.line_height, Some(relative(1.0)));
            assert_eq!(
                compact.style().text.font_weight,
                Some(Theme::weight_display())
            );
            let _ = compact.into_any_element();

            let mut wide = render_sidebar_keycap("CTRL", &theme);
            assert_eq!(wide.style().min_size.width, Some(px(20.0).into()));
            assert_eq!(wide.style().size.width, None);
            let _ = wide.into_any_element();

            let mut group = render_new_session_kbd_group(vec!["CTRL".into(), "N".into()], &theme);
            assert_eq!(group.style().gap.width, Some(px(4.0).into()));
            let _ = group.into_any_element();
        }
    }
}

#[test]
fn collect_options_ranks_selected_first_filters_hidden_and_includes_fleet() {
    let empty = SidebarState::default();
    assert!(collect_new_session_options(&empty).is_empty());

    let single = SidebarState {
        agents: vec![make_agent("primary-agent", "Primary", true)],
        selected_agent: Some("primary-agent".into()),
        ..SidebarState::default()
    };
    let single_opts = collect_new_session_options(&single);
    assert_eq!(single_opts.len(), 1);
    assert!(single_opts[0].is_selected);
    assert_eq!(
        single_opts[0].gateway_label,
        strings::SETTINGS_GATEWAY_WEBAPP_HOST_TITLE
    );

    let multi = SidebarState {
        host_label: Some("  mac-studio  ".into()),
        agents: vec![
            make_agent("zoe", "Zoe", false),
            make_agent("bot-agent", "Bot Agent", false),
            make_agent("hidden-one", "Alpha", false),
            make_agent("primary-agent", "primary", true),
            make_agent("blank-name", "   ", false),
        ],
        hidden_agents: vec!["hidden-one".into()],
        selected_agent: Some("primary-agent".into()),
        fleet_groups: vec![FleetMachineGroup {
            connection_id: "conn-2".into(),
            label: "Build Box".into(),
            agents: vec![FleetAgentRow {
                connection_id: "conn-2".into(),
                profile: "ops".into(),
                target_profile: "ops-target".into(),
                display_name: "Ops Runner".into(),
                ..FleetAgentRow::default()
            }],
            ..FleetMachineGroup::default()
        }],
        ..SidebarState::default()
    };

    let opts = collect_new_session_options(&multi);
    let keys: Vec<&str> = opts.iter().map(|o| o.action_key.as_str()).collect();
    assert_eq!(
        keys,
        vec![
            "primary-agent",
            "blank-name",
            "bot-agent",
            &encode_fleet_agent_target("conn-2", "ops-target"),
            "zoe",
        ]
    );
    assert!(opts[0].is_selected);
    assert_eq!(opts[0].gateway_label, "mac-studio");
    assert_eq!(opts[1].display_name, "blank-name");
    assert!(!opts[3].is_local);
    assert_eq!(opts[3].gateway_label, "Build Box");
}

#[test]
fn collect_options_promotes_first_when_selected_agent_missing() {
    let state = SidebarState {
        agents: vec![
            make_agent("beta", "Beta", false),
            make_agent("alpha", "Alpha", false),
        ],
        selected_agent: Some("missing".into()),
        ..SidebarState::default()
    };
    let opts = collect_new_session_options(&state);
    assert_eq!(opts[0].action_key, "alpha");
    assert!(opts[0].is_selected);
    assert!(!opts[1].is_selected);
}

#[test]
fn pick_and_blank_actions_dispatch_real_sidebar_actions() {
    let state = SidebarState {
        agents: vec![
            make_agent("default", "Hermes", false),
            make_agent("reviewer", "Reviewer", true),
        ],
        selected_agent: Some("reviewer".into()),
        fleet_groups: vec![FleetMachineGroup {
            connection_id: "remote-1".into(),
            label: "Remote".into(),
            agents: vec![FleetAgentRow {
                connection_id: "remote-1".into(),
                profile: "worker".into(),
                target_profile: "worker".into(),
                display_name: "Worker".into(),
                ..FleetAgentRow::default()
            }],
            ..FleetMachineGroup::default()
        }],
        ..SidebarState::default()
    };
    let opts = collect_new_session_options(&state);
    let reviewer = &opts[0];
    let default_opt = &opts[1];
    let fleet_opt = &opts[2];

    assert_eq!(pick_option_action(reviewer), SidebarAction::NewChat);
    assert_eq!(
        pick_option_action(default_opt),
        SidebarAction::NewChatForAgent("default".into())
    );
    assert_eq!(
        pick_option_action(fleet_opt),
        SidebarAction::NewChatForAgent(encode_fleet_agent_target("remote-1", "worker"))
    );
    assert_eq!(
        blank_chat_action(&opts),
        SidebarAction::NewChatForAgent("default".into())
    );

    let default_active = SidebarState {
        agents: vec![
            make_agent("default", "Hermes", true),
            make_agent("reviewer", "Reviewer", false),
        ],
        selected_agent: Some("default".into()),
        ..SidebarState::default()
    };
    assert_eq!(
        blank_chat_action(&collect_new_session_options(&default_active)),
        SidebarAction::NewChat
    );

    let no_default = SidebarState {
        agents: vec![
            make_agent("primary-agent", "Primary", true),
            make_agent("bot-agent", "Bot", false),
        ],
        selected_agent: Some("primary-agent".into()),
        ..SidebarState::default()
    };
    assert_eq!(
        blank_chat_action(&collect_new_session_options(&no_default)),
        SidebarAction::NewChat
    );
}

#[test]
fn responsive_keycap_hiding_width_clamping_and_bounds_union() {
    assert!(!should_hide_keycaps(None));
    assert!(!should_hide_keycaps(Some(rect(0.0, 0.0, 0.0, 40.0))));
    assert!(should_hide_keycaps(Some(rect(0.0, 0.0, 180.0, 40.0))));
    assert!(should_hide_keycaps(Some(rect(0.0, 0.0, 240.0, 40.0))));
    assert!(!should_hide_keycaps(Some(rect(0.0, 0.0, 240.5, 40.0))));
    assert!(!should_hide_keycaps(Some(rect(0.0, 0.0, 300.0, 40.0))));
    assert!(!should_hide_keycaps(Some(rect(0.0, 0.0, f32::NAN, 40.0))));

    assert_eq!(resolved_menu_width(None), 240.0);
    assert_eq!(
        resolved_menu_width(Some(rect(0.0, 0.0, 180.0, 40.0))),
        240.0
    );
    assert_eq!(
        resolved_menu_width(Some(rect(0.0, 0.0, 300.0, 40.0))),
        300.0
    );
    assert_eq!(
        resolved_menu_width(Some(rect(0.0, 0.0, f32::INFINITY, 40.0))),
        240.0
    );

    assert_eq!(union_split_bounds(&[]), None);
    let main = rect(221.0, 97.0, 241.0, 40.0);
    let trigger = rect(462.0, 97.0, 59.0, 40.0);
    assert_eq!(union_split_bounds(&[main]), Some(main));
    assert_eq!(
        union_split_bounds(&[main, trigger]),
        Some(rect(221.0, 97.0, 300.0, 40.0))
    );
}

#[test]
fn escape_keystroke_matches_only_unmodified_escape() {
    let make = |key: &str, modifiers: Modifiers| gpui::KeyDownEvent {
        keystroke: Keystroke {
            modifiers,
            key: key.to_owned(),
            key_char: None,
        },
        is_held: false,
        prefer_character_input: false,
    };
    assert!(is_escape_keystroke(&make("escape", Modifiers::none())));
    assert!(!is_escape_keystroke(&make("enter", Modifiers::none())));
    assert!(!is_escape_keystroke(&make("escape", Modifiers::shift())));
    assert!(!is_escape_keystroke(&make("escape", Modifiers::control())));
}

#[test]
fn split_button_trigger_orb_and_menu_surface_geometry_match_spec() {
    let handler = action_handler(|_, _, _| {});
    let state = SidebarState {
        host_label: Some("local".into()),
        agents: vec![
            make_agent("primary-agent", "Primary", true),
            make_agent("bot-agent", "Bot", false),
        ],
        selected_agent: Some("primary-agent".into()),
        ..SidebarState::default()
    };
    let opts = collect_new_session_options(&state);

    for theme in [Theme::dark(), Theme::light()] {
        let mut slot = render_new_session_slot(&state, &theme, &handler);
        assert_eq!(
            slot.style().size.height,
            Some(px(spacing::PORTAL_ROW_PANEL).into())
        );
        assert_eq!(slot.style().border_widths.top, None);
        assert_eq!(
            slot.style().corner_radii.top_left,
            Some(px(radius::PORTAL_RADIUS_CONTROL).into())
        );
        assert_eq!(slot.style().background, Some(theme.sidebar_action().into()));
        let _ = slot.into_any_element();

        let mut main = render_new_chat_main_button(false, &theme, None, &handler);
        assert_eq!(main.style().background, Some(theme.transparent().into()));
        assert_eq!(main.style().corner_radii.top_left, Some(px(0.0).into()));
        assert_eq!(
            main.style().gap.width,
            Some(px(spacing::PORTAL_SIDEBAR_ACTION_GAP).into())
        );
        assert_eq!(
            main.style().padding.left,
            Some(px(spacing::PORTAL_SIDEBAR_ACTION_PAD).into())
        );
        let _ = main.into_any_element();

        let mut closed = render_picker_trigger(&opts[0], false, &theme);
        assert_eq!(closed.style().border_widths.left, Some(px(1.0).into()));
        assert_eq!(
            closed.style().border_color,
            Some(theme.sidebar_action_rim())
        );
        assert_eq!(closed.style().padding.left, Some(px(10.0).into()));
        assert_eq!(
            closed.style().padding.right,
            Some(px(spacing::PORTAL_SIDEBAR_ACTION_PAD).into())
        );
        assert_eq!(closed.style().gap.width, Some(px(4.0).into()));
        assert_eq!(closed.style().background, Some(theme.transparent().into()));
        let _ = closed.into_any_element();

        let mut open = render_picker_trigger(&opts[0], true, &theme);
        assert_eq!(open.style().background, Some(theme.sidebar_press().into()));
        let _ = open.into_any_element();

        let mut trigger_orb = render_picker_orb(&opts[0].card, None, 20.0, &theme);
        assert_eq!(trigger_orb.style().size.width, Some(px(20.0).into()));
        assert_eq!(trigger_orb.style().size.height, Some(px(20.0).into()));
        let _ = trigger_orb.into_any_element();

        let mut option_orb = render_picker_orb(&opts[1].card, None, 22.0, &theme);
        assert_eq!(option_orb.style().size.width, Some(px(22.0).into()));
        assert_eq!(option_orb.style().size.height, Some(px(22.0).into()));
        let _ = option_orb.into_any_element();

        let mut surface = build_picker_menu_surface(
            &opts,
            300.0,
            PICKER_MENU_MAX_LIST_HEIGHT_PX,
            &theme,
            None,
            &handler,
        );
        assert_eq!(surface.style().min_size.width, Some(px(240.0).into()));
        assert_eq!(surface.style().size.width, Some(px(300.0).into()));
        assert_eq!(surface.style().overflow.x, Some(gpui::Overflow::Hidden));
        assert_eq!(
            surface.style().border_widths.top,
            if theme.is_dark() {
                Some(px(1.0).into())
            } else {
                None
            }
        );
        let _ = surface.into_any_element();

        let mut narrow = build_picker_menu_surface(
            &opts,
            120.0,
            PICKER_MENU_MAX_LIST_HEIGHT_PX,
            &theme,
            None,
            &handler,
        );
        assert_eq!(narrow.style().size.width, Some(px(240.0).into()));
        let _ = narrow.into_any_element();
    }
}

#[test]
fn collect_options_dedups_skips_blank_or_malformed_targets_and_keeps_single_selected() {
    let mut state = SidebarState {
        host_label: Some("   ".into()),
        agents: vec![
            make_agent("", "Empty Profile", true),
            make_agent("   ", "Whitespace Profile", false),
            make_agent(&encode_fleet_agent_target("c", "t"), "Spoofed Fleet", false),
            make_agent("alpha", "Alpha One", true),
            make_agent("alpha", "Alpha Duplicate", true),
            make_agent("beta", "Beta", true),
            make_agent("  gamma  ", "   ", false),
        ],
        selected_agent: None,
        fleet_groups: vec![FleetMachineGroup {
            connection_id: "  node-a  ".into(),
            label: "   ".into(),
            agents: vec![
                // Falls back to group connection_id and row profile; handle fills blank display_name.
                FleetAgentRow {
                    connection_id: "   ".into(),
                    profile: "ops".into(),
                    target_profile: " ".into(),
                    display_name: "  ".into(),
                    handle: "  @ops  ".into(),
                    ..FleetAgentRow::default()
                },
                // Duplicate resolving to the exact same (node-a, ops) target is dropped.
                FleetAgentRow {
                    connection_id: "node-a".into(),
                    profile: "other".into(),
                    target_profile: "ops".into(),
                    display_name: "Ops Dup".into(),
                    ..FleetAgentRow::default()
                },
                // Malformed unit separator and empty targets are dropped.
                FleetAgentRow {
                    connection_id: "node\x1fa".into(),
                    profile: "bad1".into(),
                    target_profile: "bad1".into(),
                    display_name: "Bad Conn".into(),
                    ..FleetAgentRow::default()
                },
                FleetAgentRow {
                    connection_id: "node-a".into(),
                    profile: "bad\x1f2".into(),
                    target_profile: "bad\x1f2".into(),
                    display_name: "Bad Target".into(),
                    ..FleetAgentRow::default()
                },
                FleetAgentRow {
                    connection_id: "node-a".into(),
                    profile: "   ".into(),
                    target_profile: "".into(),
                    display_name: "Missing Target".into(),
                    ..FleetAgentRow::default()
                },
            ],
            ..FleetMachineGroup::default()
        }],
        ..SidebarState::default()
    };
    state.fleet_groups.push(FleetMachineGroup {
        connection_id: "   ".into(),
        label: "No Conn".into(),
        agents: vec![FleetAgentRow {
            connection_id: "".into(),
            profile: "orphan".into(),
            target_profile: "orphan".into(),
            display_name: "Orphan".into(),
            ..FleetAgentRow::default()
        }],
        ..FleetMachineGroup::default()
    });

    let opts = collect_new_session_options(&state);
    assert_eq!(opts.iter().filter(|o| o.is_selected).count(), 1);
    let keys: Vec<&str> = opts.iter().map(|o| o.action_key.as_str()).collect();
    assert_eq!(
        keys,
        vec![
            "alpha",
            &encode_fleet_agent_target("node-a", "ops"),
            "beta",
            "  gamma  ",
        ]
    );
    assert_eq!(opts[1].display_name, "@ops");
    assert_eq!(opts[1].gateway_label, "node-a");
    assert_eq!(opts[1].card.profile, "ops");
    assert_eq!(
        crate::model::decode_fleet_agent_target(&opts[1].action_key),
        Some(("node-a", "ops"))
    );
    assert_eq!(opts[3].display_name, "gamma");
    // Second locally marked agent is not selected, so picking it dispatches NewChatForAgent.
    assert_eq!(pick_option_action(&opts[0]), SidebarAction::NewChat);
    assert_eq!(
        pick_option_action(&opts[2]),
        SidebarAction::NewChatForAgent("beta".into())
    );
    assert_eq!(
        opts[0].gateway_label,
        strings::SETTINGS_GATEWAY_WEBAPP_HOST_TITLE
    );
}

#[test]
fn collect_options_all_hidden_and_duplicate_single_agent_collapse_picker() {
    let all_hidden = SidebarState {
        agents: vec![make_agent("a", "A", true), make_agent("b", "B", false)],
        hidden_agents: vec!["a".into(), "b".into()],
        ..SidebarState::default()
    };
    assert!(collect_new_session_options(&all_hidden).is_empty());

    let dup_single = SidebarState {
        agents: vec![make_agent("a", "A", true), make_agent("a", "A", false)],
        ..SidebarState::default()
    };
    assert_eq!(collect_new_session_options(&dup_single).len(), 1);
}

#[test]
fn bounds_validation_prevents_nan_contains_bypass_poison_union_and_refresh_spin() {
    let valid = rect(100.0, 40.0, 60.0, 40.0);
    let nan_size = rect(0.0, 0.0, f32::NAN, f32::NAN);
    let neg_size = rect(10.0, 10.0, -5.0, 40.0);
    let inf_origin = rect(f32::INFINITY, 0.0, 50.0, 40.0);
    let overflow_edge = rect(f32::MAX, 0.0, f32::MAX, 40.0);

    // Raw GPUI Bounds::contains returns true for (0,0,NaN,NaN) because Pixels::cmp uses total_cmp.
    assert!(nan_size.contains(&point(px(500.0), px(500.0))));
    assert!(!bounds_contains_point(
        nan_size,
        point(px(500.0), px(500.0))
    ));
    assert!(!bounds_contains_point(valid, point(px(f32::NAN), px(50.0))));
    assert!(!bounds_contains_point(neg_size, point(px(10.0), px(20.0))));
    assert!(!bounds_contains_point(
        overflow_edge,
        point(px(f32::MAX), px(10.0))
    ));
    assert!(bounds_contains_point(valid, point(px(100.0), px(40.0))));
    assert!(!bounds_contains_point(valid, point(px(160.0), px(40.0))));

    // Only left mouse-down inside valid trigger skips outside dismissal.
    assert!(!should_dismiss_on_outside_mouse_down(
        MouseButton::Left,
        point(px(120.0), px(60.0)),
        Some(valid),
    ));
    assert!(should_dismiss_on_outside_mouse_down(
        MouseButton::Right,
        point(px(120.0), px(60.0)),
        Some(valid),
    ));
    assert!(should_dismiss_on_outside_mouse_down(
        MouseButton::Middle,
        point(px(120.0), px(60.0)),
        Some(valid),
    ));
    assert!(should_dismiss_on_outside_mouse_down(
        MouseButton::Left,
        point(px(500.0), px(500.0)),
        Some(nan_size),
    ));

    // union_split_bounds drops poisoned/negative/overflow bounds instead of tainting valid ones.
    assert_eq!(union_split_bounds(&[nan_size]), None);
    assert_eq!(union_split_bounds(&[neg_size, inf_origin]), None);
    assert_eq!(union_split_bounds(&[valid, nan_size]), Some(valid));
    assert_eq!(union_split_bounds(&[nan_size, valid]), Some(valid));
    assert_eq!(
        union_split_bounds(&[
            rect(-f32::MAX, 0.0, 10.0, 40.0),
            rect(f32::MAX, 0.0, 0.0, 40.0)
        ]),
        None
    );

    // Repeated NaN bounds never spin window.refresh() even while open.
    assert!(!should_refresh_bounds(Some(nan_size), Some(nan_size), true));
    assert!(!should_refresh_bounds(None, Some(nan_size), true));
    assert!(should_refresh_bounds(
        Some(valid),
        Some(rect(100.0, 40.0, 80.0, 40.0)),
        true
    ));
    assert!(!should_refresh_bounds(
        Some(valid),
        Some(rect(100.0, 40.0, 80.0, 40.0)),
        false
    ));
}

#[test]
fn menu_dimensions_scroll_container_and_large_utf8_rtl_lists_stay_bounded() {
    assert_eq!(clamp_menu_width_in_viewport(300.0, 1440.0), 300.0);
    assert_eq!(clamp_menu_width_in_viewport(f32::MAX, 1440.0), 1424.0);
    assert_eq!(clamp_menu_width_in_viewport(-50.0, 1440.0), 240.0);
    assert_eq!(clamp_menu_width_in_viewport(300.0, 200.0), 240.0);
    assert_eq!(clamp_menu_width_in_viewport(500.0, f32::NAN), 240.0);

    assert_eq!(resolved_list_max_height(900.0), 320.0);
    assert_eq!(resolved_list_max_height(300.0), 180.0);
    assert_eq!(resolved_list_max_height(100.0), 42.0);
    assert_eq!(resolved_list_max_height(-40.0), 42.0);
    assert_eq!(resolved_list_max_height(f32::NAN), 320.0);

    let agents: Vec<AgentCardModel> = (0..600)
        .rev()
        .map(|i| {
            let name = match i % 3 {
                0 => format!("Agent-{i:03}-{}", "long".repeat(20)),
                1 => format!("مرحبا-{i:03}-שלום"),
                _ => format!("日本語🚀-{i:03}"),
            };
            make_agent(&format!("agent-{i:03}"), &name, i == 42)
        })
        .collect();
    let state = SidebarState {
        host_label: Some("خادم-طويل-جداً-machine-name".repeat(4)),
        agents,
        selected_agent: Some("agent-042".into()),
        ..SidebarState::default()
    };
    let opts = collect_new_session_options(&state);
    assert_eq!(opts.len(), 600);
    assert_eq!(opts[0].action_key, "agent-042");
    assert!(opts[0].is_selected);

    // Block-layout scroll container (display != Flex) with bounded max_h and vertical scroll.
    let handler = action_handler(|_, _, _| {});
    let theme = Theme::dark();
    let mut list = build_picker_options_list(&opts, 180.0, &theme, &None, &handler);
    assert_eq!(list.style().display, None);
    assert_eq!(list.style().max_size.height, Some(px(180.0).into()));
    assert_eq!(list.style().overflow.y, Some(gpui::Overflow::Scroll));
    let _ = list.into_any_element();

    // Non-finite max height falls back cleanly to PICKER_MENU_MAX_LIST_HEIGHT_PX.
    let mut fallback = build_picker_options_list(&opts[..2], f32::NAN, &theme, &None, &handler);
    assert_eq!(
        fallback.style().max_size.height,
        Some(px(PICKER_MENU_MAX_LIST_HEIGHT_PX).into())
    );
    let _ = fallback.into_any_element();

    // Search-visible slot still builds cleanly with suppressed picker options.
    let search_state = SidebarState {
        search_open: true,
        ..state
    };
    let _ = render_new_session_slot(&search_state, &theme, &handler).into_any_element();
}

#[test]
fn escape_keystroke_rejects_all_modifiers() {
    let make = |key: &str, modifiers: Modifiers| gpui::KeyDownEvent {
        keystroke: Keystroke {
            modifiers,
            key: key.to_owned(),
            key_char: None,
        },
        is_held: false,
        prefer_character_input: false,
    };
    for mods in [
        Modifiers {
            alt: true,
            ..Modifiers::none()
        },
        Modifiers {
            platform: true,
            ..Modifiers::none()
        },
        Modifiers {
            function: true,
            ..Modifiers::none()
        },
        Modifiers {
            control: true,
            shift: true,
            ..Modifiers::none()
        },
    ] {
        assert!(!is_escape_keystroke(&make("escape", mods)));
    }
    assert!(is_escape_keystroke(&make("escape", Modifiers::none())));
}

#[test]
fn new_chat_for_agent_updates_sidebar_selection_and_fleet_only_fallback() {
    let mut state = SidebarState {
        agents: vec![
            make_agent("default", "Hermes", true),
            make_agent("ops", "Ops", false),
        ],
        selected_agent: Some("default".into()),
        ..SidebarState::default()
    };
    assert!(state.apply(SidebarAction::OpenContextMenu {
        session_id: "s-1".into(),
        pinned: false,
        anchor: point(px(10.0), px(10.0)),
    }));
    assert!(state.apply(SidebarAction::NewChatForAgent("ops".into())));
    assert_eq!(state.selected_agent.as_deref(), Some("ops"));
    assert!(!state.agents[0].selected && state.agents[1].selected);
    assert!(state.context_menu.is_none());
    assert!(!state.apply(SidebarAction::NewChatForAgent("ops".into())));

    let fleet_only = SidebarState {
        fleet_groups: vec![FleetMachineGroup {
            connection_id: "remote-1".into(),
            label: "Remote".into(),
            agents: vec![FleetAgentRow {
                connection_id: "remote-1".into(),
                profile: "worker".into(),
                target_profile: "worker".into(),
                ..FleetAgentRow::default()
            }],
            ..FleetMachineGroup::default()
        }],
        ..SidebarState::default()
    };
    let opts = collect_new_session_options(&fleet_only);
    assert!(opts.len() == 1 && opts[0].is_selected && !opts[0].is_local);
    assert_eq!(
        pick_option_action(&opts[0]),
        SidebarAction::NewChatForAgent(encode_fleet_agent_target("remote-1", "worker"))
    );
}
