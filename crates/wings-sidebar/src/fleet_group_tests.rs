use std::rc::Rc;

use gpui::{FontWeight, IntoElement};
use wings_i18n::generated::strings;

use super::*;
use crate::agents::{AGENT_OUTLINE_OPACITY, render_agents_section, sidebar_machine_fill};
use crate::model::{
    AgentAvatarSpec, FLEET_AGENT_KEY_PREFIX, SidebarAction, SidebarSection,
    decode_fleet_agent_target, is_cloud_machine_row,
};
use crate::view::render_sidebar;

fn noop_handler() -> SidebarActionHandler {
    Rc::new(|_, _, _| {})
}

fn fleet_row(conn: &str, profile: &str, name: &str, handle: &str) -> FleetAgentRow {
    FleetAgentRow {
        connection_id: conn.into(),
        profile: profile.into(),
        target_profile: profile.into(),
        display_name: name.into(),
        handle: handle.into(),
        subtitle: String::new(),
        avatar: None,
    }
}

fn sample_fleet_groups() -> Vec<FleetMachineGroup> {
    let mut alpha = fleet_row("node-east", "alpha", "Alpha", "alpha-node-east");
    alpha.subtitle = "Research node".into();
    alpha.avatar = Some(AgentAvatarSpec {
        icon_name: Some("orb:12".into()),
        mask_id: Some("violet".into()),
        ..AgentAvatarSpec::default()
    });
    let mut beta = fleet_row("node-east", "beta", "Beta", "beta");
    beta.target_profile = "beta-target".into();
    let gamma = fleet_row("cloud-west", "gamma", "Gamma", "gamma-west");
    vec![
        FleetMachineGroup {
            connection_id: "node-east".into(),
            label: "Node East".into(),
            status: HostConnectionState::Connected,
            deferred: false,
            agents: vec![alpha, beta],
        },
        FleetMachineGroup {
            connection_id: "cloud-west".into(),
            label: "Cloud West".into(),
            status: HostConnectionState::Disconnected,
            deferred: true,
            agents: vec![gamma],
        },
        FleetMachineGroup {
            connection_id: "empty-box".into(),
            label: "Empty Box".into(),
            status: HostConnectionState::Connecting,
            deferred: false,
            agents: Vec::new(),
        },
    ]
}

fn sample_six_plus_three_state() -> SidebarState {
    let agents = (0..6)
        .map(|i| AgentCardModel {
            profile: format!("local-{i}"),
            display_name: format!("Local {i}"),
            selected: i == 0,
            ..AgentCardModel::default()
        })
        .collect();
    SidebarState {
        host_label: Some("primary-host".into()),
        agents,
        selected_agent: Some("local-0".into()),
        fleet_groups: sample_fleet_groups(),
        ..SidebarState::default()
    }
}

#[test]
fn encode_and_decode_fleet_agent_target_round_trip() {
    assert_eq!(FLEET_AGENT_KEY_PREFIX, "fleet\x1f");
    for (conn, target) in [
        ("node-east", "default"),
        ("ssh:host.example.test/1", "research-2"),
        ("cloud_box", "alpha.beta"),
        ("n1", "p-é"),
    ] {
        let encoded = encode_fleet_agent_target(conn, target);
        assert!(encoded.starts_with(FLEET_AGENT_KEY_PREFIX));
        assert_eq!(decode_fleet_agent_target(&encoded), Some((conn, target)));
    }
    for bad in [
        "",
        "default",
        "fleet",
        "fleet\x1f",
        "fleet\x1fnode-east",
        "fleet\x1f\x1fdefault",
        "fleet\x1fnode-east\x1f",
        "fleet\x1f\x1f",
        "fleet\x1fa\x1fb\x1fc",
    ] {
        assert_eq!(decode_fleet_agent_target(bad), None, "bad key: {bad:?}");
    }
}

#[test]
fn empty_fleet_groups_produce_zero_extra_nodes() {
    let handler = noop_handler();
    let default_state = SidebarState::default();
    assert!(default_state.fleet_groups.is_empty());
    assert_eq!(default_state.fleet_agent_count(), 0);
    assert!(default_state.visible_fleet_groups().is_empty());
    assert_eq!(total_agent_count(4, &default_state), 4);

    for theme in [Theme::dark(), Theme::light()] {
        let cards = render_fleet_group_cards(&default_state, true, &theme, &handler);
        assert_eq!(cards.len(), 0);
        let mut only_empty = SidebarState::default();
        only_empty.fleet_groups.push(FleetMachineGroup {
            connection_id: "idle".into(),
            label: "Idle".into(),
            ..FleetMachineGroup::default()
        });
        assert_eq!(
            render_fleet_group_cards(&only_empty, false, &theme, &handler).len(),
            1
        );
        let _ = append_machines(div(), None, &default_state, false, &theme, &handler)
            .into_any_element();
        let _ = render_agents_section(&default_state, &theme, |_, _, _| {}).into_any_element();
    }
}

#[test]
fn count_badge_sums_primary_and_fleet_agents() {
    let mut state = sample_six_plus_three_state();
    assert_eq!(state.visible_agents().len(), 6);
    assert_eq!(state.fleet_agent_count(), 3);
    assert_eq!(total_agent_count(state.visible_agents().len(), &state), 9);

    // Search narrows displayed fleet rows without altering the total badge count.
    state.search_query = "gamma".into();
    assert_eq!(total_agent_count(state.visible_agents().len(), &state), 9);
    state.search_query.clear();

    // Hidden primary agent reduces only the primary portion.
    state.hidden_agents.push("local-5".into());
    assert_eq!(total_agent_count(state.visible_agents().len(), &state), 8);

    // Zero primary agents still displays the fleet total.
    state.agents.clear();
    assert_eq!(total_agent_count(state.visible_agents().len(), &state), 3);

    // Clearing fleet groups leaves only primary count.
    state.fleet_groups.clear();
    assert_eq!(total_agent_count(6, &state), 6);
}

#[test]
fn search_filters_fleet_groups_and_hides_empty_groups() {
    let handler = noop_handler();
    let dark = Theme::dark();
    let mut state = sample_six_plus_three_state();
    state.collapsed_sections.insert(SidebarSection::Agents);

    let all = state.visible_fleet_groups();
    assert_eq!(all.len(), 3);
    assert_eq!(all[0].0.connection_id, "node-east");
    assert_eq!(all[0].1.len(), 2);
    assert_eq!(all[1].0.connection_id, "cloud-west");
    assert_eq!(all[1].1.len(), 1);

    // Match by display_name (case-insensitive + surrounding whitespace).
    state.search_query = "  ALPHA ".into();
    assert!(!state.is_section_collapsed(SidebarSection::Agents));
    let by_name = state.visible_fleet_groups();
    assert_eq!(by_name.len(), 1);
    assert_eq!(by_name[0].1.len(), 1);
    assert_eq!(by_name[0].1[0].profile, "alpha");

    // Match by handle suffix and separator-folded variants.
    for query in ["GAMMA-WEST", "gamma_west", "gamma.west", "gamma  west"] {
        state.search_query = query.into();
        let by_handle = state.visible_fleet_groups();
        assert_eq!(by_handle.len(), 1, "{query:?}");
        assert_eq!(by_handle[0].0.connection_id, "cloud-west", "{query:?}");
    }
    assert_eq!(
        render_fleet_group_cards(&state, true, &dark, &handler).len(),
        1
    );

    // Match by profile slug when display_name differs.
    state.fleet_groups[0].agents[1].display_name = "Helper Two".into();
    state.search_query = "BETA".into();
    let by_profile = state.visible_fleet_groups();
    assert_eq!(by_profile.len(), 1);
    assert_eq!(by_profile[0].1[0].profile, "beta");

    // Match by group.label keeps all agents on that machine.
    state.search_query = "node east".into();
    let by_label = state.visible_fleet_groups();
    assert_eq!(by_label.len(), 1);
    assert_eq!(by_label[0].1.len(), 2);

    // Direct `matches_query` folds mixed case and separators without pre-normalization.
    assert!(state.fleet_groups[0].agents[0].matches_query("Node East", "  Node_East "));

    // Unmatched query hides every group, producing zero extra cards.
    state.search_query = "no-such-agent".into();
    assert!(state.visible_fleet_groups().is_empty());
    assert_eq!(
        render_fleet_group_cards(&state, true, &dark, &handler).len(),
        0
    );
}

#[test]
fn non_empty_fleet_groups_render_cleanly_in_dark_and_light_themes() {
    let handler = noop_handler();
    let mut state = sample_six_plus_three_state();
    let groups = state.fleet_groups.clone();

    // Check fallbacks and target encoding.
    assert_eq!(
        fleet_row_target_key(&groups[0], &groups[0].agents[1]),
        encode_fleet_agent_target("node-east", "beta-target")
    );
    let mut fallback_row = fleet_row("", "fallback-prof", " ", "");
    assert_eq!(
        fleet_row_target_key(&groups[0], &fallback_row),
        encode_fleet_agent_target("node-east", "fallback-prof")
    );
    fallback_row.target_profile = " ".into();
    assert_eq!(
        fleet_row_target_key(&groups[0], &fallback_row),
        encode_fleet_agent_target("node-east", "fallback-prof")
    );
    assert_eq!(fleet_row_display_name(&fallback_row), "fallback-prof");
    assert_eq!(fleet_row_subtitle(&fallback_row, "Node East"), "Node East");
    assert_eq!(
        fleet_row_subtitle(&groups[0].agents[0], "Node East"),
        "Research node"
    );
    assert_eq!(
        fleet_row_subtitle(&groups[0].agents[1], "Node East"),
        "beta"
    );

    let blank_group = FleetMachineGroup {
        connection_id: "conn-fallback".into(),
        label: "   ".into(),
        ..FleetMachineGroup::default()
    };
    assert_eq!(fleet_group_label(&blank_group), "conn-fallback");
    assert_eq!(Theme::weight_medium(), FontWeight::SEMIBOLD);
    assert_eq!(Theme::weight_regular(), FontWeight::MEDIUM);

    let selected_key = fleet_row_target_key(&groups[0], &groups[0].agents[0]);
    for theme in [
        Theme::dark(),
        Theme::light(),
        Theme::noir_dark(),
        Theme::mono_light(),
    ] {
        assert_eq!(
            fleet_header_status(HostConnectionState::Connected, false, &theme),
            (
                theme.status_success(),
                theme.text_primary(),
                theme.status_success(),
                strings::SHELL_GATEWAY_MENU_CONNECTED,
                "online",
            )
        );
        assert_eq!(
            fleet_header_status(HostConnectionState::Connecting, false, &theme),
            (
                theme.status_working(),
                theme.text_primary(),
                theme.status_working(),
                strings::SHELL_GATEWAY_MENU_CONNECTING,
                "pending",
            )
        );
        assert_eq!(
            fleet_header_status(HostConnectionState::Disconnected, false, &theme),
            (
                theme.sidebar_meta(),
                theme.sidebar_meta(),
                theme.sidebar_meta(),
                strings::SHELL_GATEWAY_MENU_OFFLINE,
                "offline",
            )
        );
        assert_eq!(
            fleet_header_status(HostConnectionState::Disconnected, true, &theme),
            (
                theme.sidebar_meta(),
                theme.sidebar_meta(),
                theme.sidebar_meta(),
                FLEET_ON_DEMAND_LABEL,
                "on-demand",
            )
        );

        let mut with_prior = render_fleet_group_cards(&state, true, &theme, &handler);
        assert_eq!(
            with_prior.len(),
            3,
            "a machine without agents keeps its row"
        );
        let gap = px(spacing::PORTAL_SIDEBAR_SECTION_GAP).into();
        let neg_pad = px(-spacing::PORTAL_SIDEBAR_MACHINE_PAD).into();
        for card in &mut with_prior {
            assert_eq!(card.style().margin.top, Some(gap));
            assert_eq!(card.style().margin.left, Some(neg_pad));
            assert_eq!(card.style().margin.right, Some(neg_pad));
            assert_eq!(
                card.style().background,
                Some(sidebar_machine_fill(&theme).into())
            );
        }
        for card in with_prior {
            let _ = card.into_any_element();
        }

        let mut without_prior = render_fleet_group_cards(&state, false, &theme, &handler);
        assert_eq!(without_prior[0].style().margin.top, None);
        assert_eq!(without_prior[1].style().margin.top, Some(gap));
        for card in without_prior {
            let _ = card.into_any_element();
        }

        let mut header =
            render_fleet_machine_header(&groups[1], "Cloud West".into(), false, 1, &theme);
        assert_eq!(
            header.style().min_size.height,
            Some(px(spacing::PORTAL_SIDEBAR_MACHINE_HEAD).into())
        );
        let _ = header.into_any_element();

        let expected_rest = theme.token_color(
            "portal-sidebar-agent-rule-open",
            colors::PORTAL_SIDEBAR_AGENT_RULE_OPEN,
        );
        let expected_outline = theme.text_brand().opacity(AGENT_OUTLINE_OPACITY);
        for (outline_visible, expected_border) in [(false, expected_rest), (true, expected_outline)]
        {
            let mut card = render_fleet_agent_card_with_opts(
                &groups[0],
                &groups[0].agents[0],
                "Node East",
                FleetAgentCardOpts {
                    index: 0,
                    selected_agent: Some(selected_key.as_str()),
                    outline_visible,
                    ..Default::default()
                },
                CardNeeds::none(""),
                &theme,
                &handler,
            );
            assert_eq!(card.style().border_color, Some(expected_border));
            if theme.is_dark() {
                let shadows = card.style().box_shadow.as_deref().expect("dark shadows");
                assert_eq!(
                    shadows.len(),
                    if theme.skin().is_custom_skin() { 1 } else { 2 }
                );
            }
            let _ = card.into_any_element();
        }

        let _ = render_agents_section(&state, &theme, |_, _, _| {}).into_any_element();
        let _ = render_sidebar(&state, &theme, |_, _, _| {}).into_any_element();
    }

    // Selecting a fleet agent clears primary agent selection flags.
    assert!(state.apply(SidebarAction::SelectAgent(selected_key.clone())));
    assert_eq!(state.selected_agent.as_deref(), Some(selected_key.as_str()));
    assert!(state.agents.iter().all(|a| !a.selected));

    // Collapsed Agents section skips appending fleet group cards.
    let _ = append_machines(div(), None, &state, true, &Theme::dark(), &handler).into_any_element();
}

#[test]
fn cloud_machine_predicate_and_tooltip_surface_match_28e866ada7() {
    assert_eq!(CLOUD_MACHINE_TOOLTIP_LABEL, "Hermes Cloud Machine");
    assert!(is_cloud_machine_row("cloud", None, None, None));
    assert!(is_cloud_machine_row(" Cloud ", None, None, None));
    assert!(is_cloud_machine_row(
        "remote",
        Some("acct"),
        Some("m2"),
        Some("https://lark.example")
    ));
    assert!(is_cloud_machine_row(
        "remote",
        None,
        None,
        Some("https://owl.agents.nousresearch.com")
    ));
    assert!(is_cloud_machine_row(
        "remote",
        None,
        None,
        Some("HTTPS://OWL.AGENTS.STAGING-NOUSRESEARCH.COM:8443/ws")
    ));
    for (kind, acct, mid, url) in [
        ("remote", None, None, Some("https://lab.example")),
        ("local", None, None, None),
        ("ssh", None, None, Some("studio.example")),
        ("remote", Some("acct"), Some("   "), None),
        ("remote", None, Some("m2"), None),
        (
            "remote",
            None,
            None,
            Some("https://evil.agents.nousresearch.com.attacker.test"),
        ),
        (
            "remote",
            None,
            None,
            Some("https://owl.agents.nousresearch.com@evil.test"),
        ),
        (
            "remote",
            None,
            None,
            Some("https://agents.nousresearch.com"),
        ),
        (
            "remote",
            None,
            None,
            Some("https://.agents.nousresearch.com"),
        ),
        ("remote", None, None, Some("owl.agents.nousresearch.com")),
    ] {
        assert!(
            !is_cloud_machine_row(kind, acct, mid, url),
            "must reject ({kind:?}, {acct:?}, {mid:?}, {url:?})"
        );
    }

    let mut state = sample_six_plus_three_state();
    // Never guess from `connection_id` or `label` substrings like `"cloud-west"`.
    assert!(!state.is_cloud_connection("cloud-west"));
    assert!(!state.is_cloud_connection(""));
    state.cloud_connections.insert("cloud-west".into());
    assert!(state.is_cloud_connection("cloud-west"));
    assert!(state.is_cloud_connection(" cloud-west "));
    assert!(!state.is_cloud_connection("node-east"));

    let handler = noop_handler();
    for theme in [
        Theme::dark(),
        Theme::light(),
        Theme::noir_dark(),
        Theme::mono_light(),
    ] {
        let mut tip = cloud_machine_tooltip_surface(&theme);
        assert_eq!(tip.style().background, Some(theme.floating().into()));
        assert_eq!(tip.style().border_color, Some(theme.border_floating()));
        assert_eq!(
            tip.style().text.font_family.as_deref(),
            Some(wings_ui::theme::FONT_BODY)
        );
        assert_eq!(tip.style().text.font_weight, Some(Theme::weight_regular()));
        assert_eq!(tip.style().text.color, Some(theme.text_primary()));
        let _ = tip.into_any_element();

        for is_cloud in [false, true] {
            let _ = render_fleet_machine_header(
                &state.fleet_groups[1],
                "Night owl".into(),
                is_cloud,
                1,
                &theme,
            )
            .into_any_element();
        }
        let cards = render_fleet_group_cards(&state, true, &theme, &handler);
        assert_eq!(cards.len(), 3);
        for card in cards {
            let _ = card.into_any_element();
        }
    }
}
