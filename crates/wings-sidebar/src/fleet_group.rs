//! Secondary-machine agent groups rendered beneath the primary host inside `Agents`.
//!
//! Mirrors `519585b` `portal-agent-groups.tsx` (`[data-slot='gateway-group']` sibling cards)
//! and `portal-sidebar.css:1252-1260,1513-1567` using generated tokens only.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use wings_ui::scale::px;

use gpui::{
    AnyView, App, AppContext, BoxShadow, Context, Div, Hsla, InteractiveElement, IntoElement,
    ParentElement, Render, SharedString, Stateful, StatefulInteractiveElement, Styled, Window, div,
    point, prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{colors, font_size, line_height_px, radius, spacing};
use wings_ui::Theme;
use wings_ui::theme::css_shadow_blur;

use super::agent_card::{AGENT_CARD_GROUP, AgentCardFlags, AgentCardRow, agent_card_grounds};
use super::{
    DEVICE_ACTION_HEIGHT_PX, DEVICE_ROW_GAP_PX, agent_card_border_color, agent_card_gradient_for,
    agent_sections, fleet_machine, host_status_presentation, machine_card_container,
};
use crate::model::{
    AgentCardModel, FleetAgentRow, FleetMachineGroup, HostConnectionState, IdCounter,
    SidebarActionHandler, SidebarState, SidebarStyle, encode_fleet_agent_target, item_id,
    scoped_id,
};
use crate::scroll_focus::observe_container;
use crate::style::{render_machine_status_slot, render_sized_avatar_tile};
use crate::waiting::CardNeeds;

const FLEET_ON_DEMAND_LABEL: &str = "On demand";
/// Exact English tooltip copy from `28e866ada7:apps/desktop/src/i18n/en.ts:4482`
/// (`shell.gatewayMenu.cloudMachine`).
pub(crate) const CLOUD_MACHINE_TOOLTIP_LABEL: &str = strings::SHELL_GATEWAY_MENU_CLOUD_MACHINE;

struct CloudMachineTooltip {
    theme: Theme,
}

/// Builds the floating Portal tooltip surface shown on Hermes Cloud machine names.
pub(crate) fn cloud_machine_tooltip_surface(theme: &Theme) -> Div {
    div()
        .px(px(spacing::PORTAL_SPACE_COMPACT))
        .py(px(spacing::PORTAL_SPACE_TIGHT))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .bg(theme.floating())
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .font_family(wings_ui::faces::body())
        .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_LABEL_LINE))
        .font_weight(Theme::weight_regular())
        .text_color(theme.text_primary())
        .whitespace_nowrap()
        .child(CLOUD_MACHINE_TOOLTIP_LABEL)
}

impl Render for CloudMachineTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        cloud_machine_tooltip_surface(&self.theme)
    }
}

fn cloud_machine_tooltip(theme: Theme, cx: &mut App) -> AnyView {
    cx.new(|_| CloudMachineTooltip { theme }).into()
}

fn hidden_agent_set(state: &SidebarState) -> HashSet<&str> {
    state.hidden_agents.iter().map(String::as_str).collect()
}

pub(crate) fn is_fleet_row_hidden(
    group: &FleetMachineGroup,
    row: &FleetAgentRow,
    hidden: &HashSet<&str>,
) -> bool {
    if hidden.is_empty() {
        return false;
    }
    let target_key = fleet_row_target_key(group, row);
    hidden.contains(target_key.as_str()) || hidden.contains(row.profile.as_str())
}

/// Returns the `Agents` section count badge value (`primary_visible + visible fleet` total),
/// excluding fleet rows matched by `state.hidden_agents`.
pub(crate) fn total_agent_count(primary_visible: usize, state: &SidebarState) -> usize {
    if state.hidden_agents.is_empty() {
        return primary_visible + state.fleet_agent_count();
    }
    let hidden = hidden_agent_set(state);
    let fleet_visible: usize = state
        .fleet_groups
        .iter()
        .map(|group| {
            group
                .agents
                .iter()
                .filter(|row| !is_fleet_row_hidden(group, row, &hidden))
                .count()
        })
        .sum();
    primary_visible + fleet_visible
}

/// Resolves `(dot_tone, host_ink, caption_ink, caption_text, tone_key)` for a fleet machine header.
pub(crate) fn fleet_header_status(
    status: HostConnectionState,
    deferred: bool,
    theme: &Theme,
) -> (Hsla, Hsla, Hsla, &'static str, &'static str) {
    let (tone, host_ink, status_label, tone_key) = host_status_presentation(status, theme);
    if deferred {
        (
            tone,
            host_ink,
            theme.sidebar_meta(),
            FLEET_ON_DEMAND_LABEL,
            "on-demand",
        )
    } else {
        (tone, host_ink, tone, status_label, tone_key)
    }
}

/// Encodes the [`crate::model::SidebarAction::SelectAgent`] key for a fleet agent row.
pub(crate) fn fleet_row_target_key(group: &FleetMachineGroup, row: &FleetAgentRow) -> String {
    let conn = if row.connection_id.trim().is_empty() {
        group.connection_id.as_str()
    } else {
        row.connection_id.as_str()
    };
    let target = if row.target_profile.trim().is_empty() {
        row.profile.as_str()
    } else {
        row.target_profile.as_str()
    };
    encode_fleet_agent_target(conn, target)
}

/// Resolves the primary label rendered on a secondary-machine card header.
pub(crate) fn fleet_group_label(group: &FleetMachineGroup) -> String {
    let trimmed = group.label.trim();
    if trimmed.is_empty() {
        group.connection_id.clone()
    } else {
        trimmed.to_owned()
    }
}

/// Resolves the display title for a fleet agent row (`display_name` -> `handle` -> `profile`).
pub(crate) fn fleet_row_display_name(row: &FleetAgentRow) -> String {
    for candidate in [&row.display_name, &row.handle, &row.profile] {
        let trimmed = candidate.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    row.profile.clone()
}

/// Resolves the muted subtitle for a fleet agent row (`subtitle` -> `handle` -> `group_label`).
pub(crate) fn fleet_row_subtitle(row: &FleetAgentRow, group_label: &str) -> String {
    for candidate in [row.subtitle.as_str(), row.handle.as_str(), group_label] {
        let trimmed = candidate.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    row.profile.clone()
}

/// Appends `own`, the connected machine's card, and the other machines' cards to `section` in the
/// user's order. `collapsed` leaves only `own`.
pub(crate) fn append_machines(
    section: Div,
    own: Option<Div>,
    state: &SidebarState,
    collapsed: bool,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Div {
    if collapsed || state.fleet_groups.is_empty() {
        return section.children(own);
    }
    let first = crate::fleet_state::above_own(state);
    let ids = |groups: &[FleetMachineGroup]| -> HashSet<String> {
        groups.iter().map(|g| g.connection_id.clone()).collect()
    };
    let above = ids(&state.fleet_groups[..first]);
    let mut cards = fleet_cards(state, own.is_some() && first == 0, theme, handler);
    let below = cards.split_off(
        cards
            .iter()
            .take_while(|(id, _)| above.contains(id))
            .count(),
    );
    let gap = !cards.is_empty();
    section
        .children(cards.into_iter().map(|(_, card)| card))
        .children(own.map(|own| own.when(gap, |el| el.mt(px(spacing::PORTAL_SIDEBAR_SECTION_GAP)))))
        .children(below.into_iter().map(|(_, card)| card))
}

#[cfg(test)]
pub(crate) fn render_fleet_group_cards(
    state: &SidebarState,
    has_preceding: bool,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Vec<Stateful<Div>> {
    let cards = fleet_cards(state, has_preceding, theme, handler);
    cards.into_iter().map(|(_, card)| card).collect()
}

/// Builds one rounded machine card per non-empty, search-filtered [`FleetMachineGroup`].
fn fleet_cards(
    state: &SidebarState,
    has_preceding: bool,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Vec<(String, Stateful<Div>)> {
    let hidden = hidden_agent_set(state);
    let groups: Vec<_> = state
        .visible_fleet_groups()
        .into_iter()
        .filter_map(|(group, rows)| {
            let visible: Vec<_> = rows
                .into_iter()
                .filter(|row| !is_fleet_row_hidden(group, row, &hidden))
                .collect();
            (!visible.is_empty() || group.agents.is_empty()).then_some((group, visible))
        })
        .collect();
    if groups.is_empty() {
        return Vec::new();
    }
    let mut cards = Vec::with_capacity(groups.len());
    let mut group_ids = IdCounter::default();
    for (group_idx, (group, rows)) in groups.into_iter().enumerate() {
        let group_occ = group_ids.next(&group.connection_id);
        let label = fleet_group_label(group);
        let mut stack = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .py(px(spacing::PORTAL_SIDEBAR_MACHINE_PAD))
            .px(px(spacing::PORTAL_SIDEBAR_AGENT_INSET));
        let mut row_ids: HashMap<String, usize> = HashMap::new();
        let has_rows = !rows.is_empty();
        let key_of = |row: &&FleetAgentRow| fleet_row_target_key(group, row);
        let machine = &group.connection_id;
        let lines = agent_sections::remote_lines(rows, key_of, machine, state, theme, handler);
        for (row_idx, line) in lines.into_iter().enumerate() {
            let row = match line {
                agent_sections::Line::Section(header) => {
                    stack = stack.child(*header);
                    continue;
                }
                agent_sections::Line::Agent(row) => row,
            };
            let key = fleet_row_target_key(group, row);
            let count = row_ids.entry(key.clone()).or_insert(0);
            let row_occ = *count;
            *count += 1;
            // `28e866ada7:portal-agent-groups.tsx:247,326-328,788,801,814,882,1018` &
            // `portal-sidebar-motion.ts:364-368,401`: secondary gateway-group cards reuse
            // `<AgentCard>` with the same `.portal-agent-outline` when `open && deviceOpen`.
            let item = render_fleet_agent_card_with_opts(
                group,
                row,
                &label,
                FleetAgentCardOpts {
                    index: row_occ,
                    selected_agent: state.selected_agent.as_deref(),
                    outline_visible: true,
                    style: state.sidebar_style,
                    flags: AgentCardFlags::of(state, &key),
                    open: Some(state.fleet.agent_open(&key)),
                    description: state.bots.descriptions.get(&key).map(String::as_str),
                },
                CardNeeds::of(state, &key),
                theme,
                handler,
            )
            .when(row_idx > 0, |el| {
                el.mt(px(spacing::PORTAL_SIDEBAR_CHATS_PAD))
            });
            stack = stack
                .child(observe_container(
                    item_id("focus-fleet-agent", &key, row_occ),
                    item,
                ))
                .children(fleet_machine::agent_chats(&key, state, theme, handler));
        }
        let card_conn_id = group.connection_id.clone();
        let is_cloud = state.is_cloud_connection(&group.connection_id);
        let card = machine_card_container(theme)
            .id(item_id(
                "sidebar-fleet-group",
                &group.connection_id,
                group_occ,
            ))
            .when(has_preceding || group_idx > 0, |el| {
                // portal-sidebar.css:1258-1260: sibling gateway groups separate by section gap.
                el.mt(px(spacing::PORTAL_SIDEBAR_SECTION_GAP))
            })
            .debug_selector(move || format!("sidebar-fleet-machine-{card_conn_id}"))
            .child(observe_container(
                item_id("focus-fleet-head", &group.connection_id, group_occ),
                render_fleet_machine_header_with_style(
                    group, label, is_cloud, group_occ, state, theme, handler,
                ),
            ))
            .children(fleet_machine::sign_in_row(
                &group.connection_id,
                state,
                theme,
                handler,
            ))
            .when(
                has_rows && (state.is_searching() || state.fleet.is_open(&group.connection_id)),
                |el| el.child(stack),
            )
            .when(shows_no_agents(group, has_rows, state), |el| {
                el.child(no_agents(&group.connection_id, theme))
            });
        cards.push((group.connection_id.clone(), card));
    }
    cards
}

/// Only a machine that answered can be said to have no agents.
fn shows_no_agents(group: &FleetMachineGroup, has_rows: bool, state: &SidebarState) -> bool {
    !has_rows
        && !group.deferred
        && group.status == HostConnectionState::Connected
        && !state.is_searching()
        && state.fleet.is_open(&group.connection_id)
}

fn no_agents(machine: &str, theme: &Theme) -> Div {
    let selector = format!("sidebar-fleet-empty-{machine}");
    div()
        .debug_selector(move || selector.clone())
        .px(px(spacing::PORTAL_SIDEBAR_BLEED))
        .py(px(12.0))
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .text_color(theme.text_tertiary())
        .child(strings::PROFILES_NO_PROFILES)
}

/// Renders the compact header row using default [`SidebarStyle::Cards`] geometry.
#[cfg(test)]
pub(crate) fn render_fleet_machine_header(
    group: &FleetMachineGroup,
    label: String,
    is_cloud: bool,
    group_index: usize,
    theme: &Theme,
) -> Stateful<Div> {
    let handler: SidebarActionHandler = std::rc::Rc::new(|_, _, _| {});
    render_fleet_machine_header_with_style(
        group,
        label,
        is_cloud,
        group_index,
        &SidebarState::default(),
        theme,
        &handler,
    )
}

/// Renders the compact header row (dot, machine label, and status/on-demand caption).
///
/// Mirrors `28e866ada7:simplified-gateway-header.tsx:136-139`: attaches the
/// `"Hermes Cloud Machine"` hover tooltip strictly to the machine name when `is_cloud` is true.
pub(crate) fn render_fleet_machine_header_with_style(
    group: &FleetMachineGroup,
    label: String,
    is_cloud: bool,
    group_index: usize,
    state: &SidebarState,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    let metrics = state.sidebar_style.metrics();
    let (dot_tone, host_ink, caption_ink, caption_text, tone_key) =
        fleet_header_status(group.status, group.deferred, theme);
    let show_status = group.deferred || metrics.show_host_status_label(group.status);
    let conn_id = group.connection_id.clone();
    let tip_theme = *theme;
    let name = div()
        .flex_1()
        .min_w_0()
        .min_h(px(metrics.machine_head_h))
        .flex()
        .items_center()
        .gap(px(DEVICE_ROW_GAP_PX))
        .pr(px(4.0))
        .child(
            div()
                .flex_none()
                .size(px(spacing::PORTAL_DEVICE_DOT))
                .rounded(px(radius::PORTAL_SIDEBAR_AGENT_AVATAR_RADIUS))
                .bg(dot_tone),
        )
        .child(
            div()
                .id(item_id(
                    "sidebar-fleet-name",
                    &group.connection_id,
                    group_index,
                ))
                .min_w_0()
                .flex_1()
                .truncate()
                .text_size(px(font_size::PORTAL_TYPE_UI_SIZE))
                .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
                .font_weight(Theme::weight_regular())
                .text_color(host_ink)
                .when(is_cloud, |el| {
                    el.tooltip(move |_, cx| cloud_machine_tooltip(tip_theme, cx))
                })
                .child(SharedString::from(label)),
        );
    let status = render_machine_status_slot(
        if show_status { caption_text } else { "" },
        caption_ink,
        format!("sidebar-fleet-status-{tone_key}"),
        DEVICE_ACTION_HEIGHT_PX,
        true,
    );
    fleet_machine::machine_heading(group, name, status, group_index, state, theme, handler)
        .min_h(px(metrics.machine_head_h))
        .pl(px(spacing::PORTAL_SIDEBAR_BLEED))
        .debug_selector(move || format!("sidebar-fleet-heading-{conn_id}"))
}

/// Display state passed to [`render_fleet_agent_card_with_opts`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FleetAgentCardOpts<'a> {
    pub(crate) index: usize,
    pub(crate) selected_agent: Option<&'a str>,
    pub(crate) outline_visible: bool,
    pub(crate) style: SidebarStyle,
    pub(crate) flags: AgentCardFlags,
    /// Whether the agent's chats show below, when it can list them.
    pub(crate) open: Option<bool>,
    pub(crate) description: Option<&'a str>,
}

/// Renders one clickable secondary-machine agent card reusing [`render_agent_avatar_tile`]
/// and [`agent_card_border_color`].
pub(crate) fn render_fleet_agent_card_with_opts(
    group: &FleetMachineGroup,
    row: &FleetAgentRow,
    group_label: &str,
    opts: FleetAgentCardOpts<'_>,
    needs: CardNeeds,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    let encoded_key = fleet_row_target_key(group, row);
    let selected = opts.selected_agent == Some(encoded_key.as_str()) || opts.flags.bot_chat_focused;
    let title = fleet_row_display_name(row);
    let fallback_subtitle = fleet_row_subtitle(row, group_label);
    let (subtitle, spoken_subtitle) = super::agent_card::resting_subtitle(
        opts.style.metrics().single_line_agent,
        None,
        opts.description,
        fallback_subtitle,
    );
    let proxy = AgentCardModel {
        profile: row.profile.clone(),
        display_name: title.clone(),
        selected,
        ..AgentCardModel::default()
    };

    let bot_chat_focused = selected && opts.flags.bot_chat_focused;
    let card_bg = agent_card_gradient_for(&proxy, bot_chat_focused, theme, None);
    let hover_bg = agent_card_gradient_for(
        &proxy,
        bot_chat_focused,
        theme,
        Some(theme.token_color(
            "portal-sidebar-agent-hover",
            colors::PORTAL_SIDEBAR_AGENT_HOVER,
        )),
    );
    let card_border =
        agent_card_border_color(&proxy, bot_chat_focused, opts.outline_visible, theme);
    let subtitle_color = if selected {
        theme.token_color(
            "portal-sidebar-agent-subtitle-open",
            colors::PORTAL_SIDEBAR_AGENT_SUBTITLE_OPEN,
        )
    } else {
        theme.token_color(
            "portal-sidebar-agent-subtitle",
            colors::PORTAL_SIDEBAR_AGENT_SUBTITLE,
        )
    };

    let controls_color = if selected {
        subtitle_color
    } else {
        theme.text_tertiary()
    };
    let metrics = opts.style.metrics();
    let tile = render_sized_avatar_tile(&proxy, row.avatar.as_ref(), metrics, theme);
    let selector_id = format!("{}-{}", row.connection_id, row.profile);
    let subtitle_id = selector_id.clone();
    let (pad_y, pad_l, pad_r) = metrics.card_border_padding();

    div()
        .id(scoped_id(
            "portal-fleet-agent-card",
            &group.connection_id,
            &encoded_key,
            opts.index,
        ))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(metrics.agent_gap))
        .min_w_0()
        .w_full()
        .when(metrics.single_line_agent, |el| {
            el.min_h(px(metrics.agent_row_h))
        })
        .py(px(pad_y))
        .pl(px(pad_l))
        .pr(px(pad_r))
        .rounded(px(radius::PORTAL_SIDEBAR_AGENT_RADIUS))
        .bg(card_bg)
        .border_1()
        .border_color(card_border)
        .when(theme.is_dark(), |el| {
            let mut shadows = Vec::with_capacity(2);
            if !theme.skin().is_custom_skin() {
                shadows.push(BoxShadow {
                    color: theme.color(colors::PORTAL_RAW_AGENT_IDLE_HIGHLIGHT),
                    offset: point(px(0.0), px(1.0)),
                    blur_radius: px(0.0),
                    spread_radius: px(0.0),
                    inset: true,
                });
            }
            shadows.push(BoxShadow {
                color: theme.color(colors::PORTAL_RAW_SHADOW_20),
                offset: point(px(0.0), px(1.0)),
                blur_radius: css_shadow_blur(4.0),
                spread_radius: px(0.0),
                inset: false,
            });
            el.shadow(shadows)
        })
        .when(!opts.flags.opening, Styled::cursor_pointer)
        .hover(move |s| s.bg(hover_bg))
        .group(AGENT_CARD_GROUP)
        .debug_selector(move || format!("portal-fleet-agent-card-{selector_id}"))
        .map(|el| {
            super::agents_extra::with_card_clicks(
                el,
                &encoded_key,
                needs.open.clone(),
                opts.flags.opening,
                handler,
            )
        })
        .child(AgentCardRow {
            target: encoded_key,
            selector: subtitle_id,
            index: opts.index,
            label: title,
            machine: Some(group_label.to_owned()),
            tile,
            subtitle,
            spoken_subtitle,
            subtitle_color,
            indicator: None,
            needs,
            controls_color,
            disclosure: opts.open.map(|open| {
                let glyph = if open {
                    Icon::ChevronUp
                } else {
                    Icon::ChevronDown
                };
                (glyph, true)
            }),
            expanded: opts.open.unwrap_or(false),
            flags: opts.flags,
            grounds: agent_card_grounds(&proxy, bot_chat_focused, theme),
            metrics,
            theme: *theme,
            handler: Rc::clone(handler),
        })
}

#[cfg(test)]
#[path = "fleet_group_tests.rs"]
mod tests;

#[cfg(test)]
mod outline_tests {
    use std::rc::Rc;

    use super::*;
    use crate::agents::AGENT_OUTLINE_OPACITY;

    #[test]
    fn fleet_agent_card_outline_matches_agents_rs_across_skins() {
        assert_eq!(AGENT_OUTLINE_OPACITY, 0.60);
        let handler: SidebarActionHandler = Rc::new(|_, _, _| {});
        let row = FleetAgentRow {
            connection_id: "node-east".into(),
            profile: "alpha".into(),
            target_profile: "alpha".into(),
            display_name: "Alpha".into(),
            handle: "alpha-east".into(),
            subtitle: String::new(),
            avatar: None,
        };
        let group = FleetMachineGroup {
            connection_id: "node-east".into(),
            label: "Node East".into(),
            status: HostConnectionState::Connected,
            deferred: false,
            agents: vec![row.clone()],
        };
        let selected_key = fleet_row_target_key(&group, &row);

        for theme in [
            Theme::dark(),
            Theme::light(),
            Theme::noir_dark(),
            Theme::noir_light(),
            Theme::mono_dark(),
            Theme::mono_light(),
        ] {
            let want_outline = theme.text_brand().opacity(AGENT_OUTLINE_OPACITY);
            let want_idle = theme.token_color(
                "portal-sidebar-agent-rule",
                colors::PORTAL_SIDEBAR_AGENT_RULE,
            );
            let want_open = theme.token_color(
                "portal-sidebar-agent-rule-open",
                colors::PORTAL_SIDEBAR_AGENT_RULE_OPEN,
            );
            for (sel, want_rest) in [(None, want_idle), (Some(selected_key.as_str()), want_open)] {
                let mut open_card = render_fleet_agent_card_with_opts(
                    &group,
                    &row,
                    "Node East",
                    FleetAgentCardOpts {
                        index: 0,
                        selected_agent: sel,
                        outline_visible: true,
                        style: SidebarStyle::Cards,
                        flags: AgentCardFlags::default(),
                        open: None,
                        ..Default::default()
                    },
                    CardNeeds::none(""),
                    &theme,
                    &handler,
                );
                assert_eq!(open_card.style().border_color, Some(want_outline));
                let _ = open_card.into_any_element();

                let mut rest_card = render_fleet_agent_card_with_opts(
                    &group,
                    &row,
                    "Node East",
                    FleetAgentCardOpts {
                        index: 1,
                        selected_agent: sel,
                        outline_visible: false,
                        style: SidebarStyle::Cards,
                        flags: AgentCardFlags::default(),
                        open: None,
                        ..Default::default()
                    },
                    CardNeeds::none(""),
                    &theme,
                    &handler,
                );
                assert_eq!(rest_card.style().border_color, Some(want_rest));
                let _ = rest_card.into_any_element();
            }
        }
    }
}

#[cfg(test)]
mod hidden_agents_tests {
    use std::rc::Rc;

    use super::*;

    fn row(conn: &str, profile: &str, target: &str) -> FleetAgentRow {
        FleetAgentRow {
            connection_id: conn.into(),
            profile: profile.into(),
            target_profile: target.into(),
            display_name: profile.into(),
            handle: profile.into(),
            subtitle: String::new(),
            avatar: None,
        }
    }

    #[test]
    fn hidden_agents_exclude_fleet_rows_by_target_key_or_profile_and_drop_empty_groups() {
        let handler: SidebarActionHandler = Rc::new(|_, _, _| {});
        let theme = Theme::dark();
        let agents = (0..6)
            .map(|i| AgentCardModel {
                profile: format!("local-{i}"),
                display_name: format!("Local {i}"),
                ..AgentCardModel::default()
            })
            .collect();
        let mut state = SidebarState {
            agents,
            fleet_groups: vec![
                FleetMachineGroup {
                    connection_id: "node-east".into(),
                    label: "Node East".into(),
                    status: HostConnectionState::Connected,
                    deferred: false,
                    agents: vec![
                        row("node-east", "alpha", "alpha"),
                        row("node-east", "beta", "beta-target"),
                    ],
                },
                FleetMachineGroup {
                    connection_id: "cloud-west".into(),
                    label: "Cloud West".into(),
                    status: HostConnectionState::Connected,
                    deferred: false,
                    agents: vec![row("cloud-west", "gamma", "gamma")],
                },
            ],
            ..SidebarState::default()
        };
        assert_eq!(total_agent_count(state.visible_agents().len(), &state), 9);
        assert_eq!(
            render_fleet_group_cards(&state, true, &theme, &handler).len(),
            2
        );

        // Hide 1 primary + 1 fleet by target key + 1 fleet by profile -> 9 - 3 = 6;
        // hiding gamma empties cloud-west so only node-east renders.
        state.hidden_agents = vec![
            "local-5".into(),
            encode_fleet_agent_target("node-east", "beta-target"),
            "gamma".into(),
        ];
        assert_eq!(state.visible_agents().len(), 5);
        assert_eq!(total_agent_count(state.visible_agents().len(), &state), 6);
        let cards = render_fleet_group_cards(&state, true, &theme, &handler);
        assert_eq!(cards.len(), 1);
        for c in cards {
            let _ = c.into_any_element();
        }

        // Hiding the last fleet row leaves 0 fleet cards and keeps only primary visible count.
        state.hidden_agents.push("alpha".into());
        assert_eq!(total_agent_count(state.visible_agents().len(), &state), 5);
        assert_eq!(
            render_fleet_group_cards(&state, true, &theme, &handler).len(),
            0
        );
    }
}
