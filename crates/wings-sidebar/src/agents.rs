//! Portal sidebar `Agents` header and stacked agent card views.

use std::rc::Rc;
use wings_ui::scale::px;

#[cfg(test)]
use gpui::point;
use gpui::{
    App, Background, Div, Hsla, InteractiveElement, ParentElement, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Window, div, linear_color_stop, linear_gradient,
    prelude::FluentBuilder, relative,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{colors, font_size, line_height_px, radius, spacing};
use wings_ui::Theme;
use wings_ui::controls::icon_button;
use wings_ui::icon::icon;
#[cfg(test)]
use wings_ui::theme::css_shadow_blur;
use wings_ui::window::drag_spacer;

use self::agent_card::{AGENT_CARD_GROUP, AgentCardFlags, AgentCardRow, agent_card_grounds};
use crate::context_menu::gateway_menu::on_right_click as gateway_right_click;
use crate::model::{
    AgentAvatarSpec, AgentCardModel, HostConnectionState, IdCounter, SidebarAction,
    SidebarActionHandler, SidebarSection, SidebarState, SidebarStyle, StatusIndicatorKind, item_id,
    on_click_action,
};
use crate::rows::tabular_nums;
use crate::scroll_focus::observe_container;
use crate::style::{agent_card_dark_shadows, condensed_chat_count, render_sized_avatar_tile};
use crate::waiting::{self, CardNeeds};

#[path = "agent_card.rs"]
pub mod agent_card;
#[path = "agent_card_texture.rs"]
pub(crate) mod agent_card_texture;
#[path = "agent_menu.rs"]
pub(crate) mod agent_menu;
#[path = "agent_order.rs"]
pub mod agent_order;
#[path = "agent_sections.rs"]
pub mod agent_sections;
#[path = "agents_extra.rs"]
pub mod agents_extra;
#[path = "machine_heading.rs"]
mod machine_heading;
pub(crate) use machine_heading::render_gateway_header_with_style;
#[path = "device_menu.rs"]
pub(crate) mod device_menu;
#[path = "fleet_group.rs"]
pub(crate) mod fleet_group;
#[path = "fleet_machine.rs"]
pub(crate) mod fleet_machine;

/// Compensates GPUI `.border_1()` against Desktop's zero-layout `outline: 1px` (`519585b:portal-sidebar.css:1647-1648`).
pub(crate) const AGENT_CARD_BORDER_PX: f32 = 1.0;
/// Settled `.portal-agent-outline rect` stroke opacity when an agent and its device are open
/// (`28e866ada7:portal-sidebar-motion.ts:364-368`, `portal-sidebar.css:1593-1610`).
pub(crate) const AGENT_OUTLINE_OPACITY: f32 = 0.60;
/// Shared `line-height: 1.2` on `.portal-agent-text` (`519585b:portal-sidebar.css:1744`).
pub(crate) const AGENT_TEXT_LINE_HEIGHT: f32 = 1.2;
/// `28e866ada7:portal-sidebar.css:601`: `.portal-section-count { line-height: 1.2; }` (`14.4px` at `12px`).
pub(crate) const SECTION_COUNT_LINE_HEIGHT: f32 = 1.2;
const DEVICE_ACTION_HEIGHT_PX: f32 = 28.0;
const DEVICE_CARET_WIDTH_PX: f32 = 24.0;
const DEVICE_ROW_GAP_PX: f32 = 8.0;
const AGENT_GRADIENT_IDLE_DEG: f32 = 135.0;
const AGENT_GRADIENT_OPEN_DEG: f32 = 115.0;
const AGENT_GRADIENT_BOT_DEG: f32 = 125.0;
const AGENT_GRADIENT_LIGHT_DEG: f32 = 180.0;

/// Returns `true` when `agent`'s card should wear the solid Bot Mode cobalt fill and rim
/// (`519585b:portal-sidebar.css:1679-1682`).
///
/// Only the agent's own canonical Bot Chat tab takes the deeper cobalt highlight; selecting a
/// regular child chat of a bot-capable agent keeps the open-chat brand tint
/// (`519585b:portal-agent-groups.test.tsx:1292-1300`).
pub(crate) const fn is_bot_chat_focused(
    agent: &AgentCardModel,
    has_selected_session: bool,
) -> bool {
    agent.selected && agent.is_bot && !has_selected_session
}

/// Resolves the directional gradient angle and composited `(from, to)` stops for an agent card.
///
/// Matches `tokens/sidebar.css:122-136, 266-276, 303-315` and composites over
/// `theme.sidebar_background()` (with optional hover/press wash layered on top) as in
/// `portal-sidebar.css:1630-1632`. Custom skins (`Noir`, `Mono`) drop Portal's blue-tinted ramps
/// in favor of flat `theme.card()` (idle) and an 8% ink-lifted `theme.card()` (open/bot). The CRT
/// texture dodges into this same ground in [`agent_card_texture`].
pub(crate) fn agent_card_gradient_stops_for(
    agent: &AgentCardModel,
    bot_chat_focused: bool,
    theme: &Theme,
    wash: Option<Hsla>,
) -> (f32, Hsla, Hsla) {
    let ground = theme.sidebar_background();
    let (angle, from_raw, to_raw) = if theme.skin().is_custom_skin() {
        let base = theme.card();
        let fill = if agent.selected {
            base.blend(theme.token_color("portal-raw-ink-8", colors::PORTAL_RAW_INK_8))
        } else {
            base
        };
        (AGENT_GRADIENT_LIGHT_DEG, fill, fill)
    } else if theme.is_dark() {
        if agent.selected && bot_chat_focused {
            (
                AGENT_GRADIENT_BOT_DEG,
                theme.color(colors::PORTAL_RAW_AGENT_BOT_FROM),
                theme.color(colors::PORTAL_RAW_AGENT_BOT_TO),
            )
        } else if agent.selected {
            (
                AGENT_GRADIENT_OPEN_DEG,
                theme.color(colors::PORTAL_RAW_AGENT_CHAT_FROM),
                theme.color(colors::PORTAL_RAW_AGENT_CHAT_TO),
            )
        } else {
            (
                AGENT_GRADIENT_IDLE_DEG,
                theme.color(colors::PORTAL_RAW_AGENT_IDLE_FROM),
                theme.color(colors::PORTAL_RAW_AGENT_IDLE_TO),
            )
        }
    } else {
        let fill = theme.color(colors::PORTAL_SURFACE_BRAND_CARD);
        (AGENT_GRADIENT_LIGHT_DEG, fill, fill)
    };

    let mut from = ground.blend(from_raw);
    let mut to = ground.blend(to_raw);
    if let Some(overlay) = wash {
        from = from.blend(overlay);
        to = to.blend(overlay);
    }
    (angle, from, to)
}

/// Builds the directional GPUI gradient fill for an agent card using generated tokens only.
#[cfg(test)]
pub(crate) fn agent_card_gradient(
    agent: &AgentCardModel,
    theme: &Theme,
    wash: Option<Hsla>,
) -> Background {
    agent_card_gradient_for(agent, agent.is_bot, theme, wash)
}

pub(crate) fn agent_card_gradient_for(
    agent: &AgentCardModel,
    bot_chat_focused: bool,
    theme: &Theme,
    wash: Option<Hsla>,
) -> Background {
    let (angle, from, to) = agent_card_gradient_stops_for(agent, bot_chat_focused, theme, wash);
    linear_gradient(
        angle,
        linear_color_stop(from, 0.0),
        linear_color_stop(to, 1.0),
    )
}

/// Resolves the host/machine outer container fill (`--portal-sidebar-machine-fill`,
/// `tokens/sidebar.css:91`, `portal-sidebar.css:1513-1518`), routing through `Theme::token_color`
/// so `Portal`, `Noir`, and `Mono` each pick up their generated 2% ink wash.
pub(crate) fn sidebar_machine_fill(theme: &Theme) -> Hsla {
    theme.token_color(
        "portal-sidebar-machine-fill",
        colors::PORTAL_SIDEBAR_MACHINE_FILL,
    )
}

/// Builds the `[data-slot='gateway-group']` rounded card wrapping a host's label, agent cards,
/// and active-agent project/chat sections (`portal-sidebar.css:1513-1518,1562-1567`).
///
/// Omits `.w_full()` so negative inline margins (`-PORTAL_SIDEBAR_MACHINE_PAD`) stretch the
/// card symmetrically by `5px` on each side past the sidebar content column instead of shifting
/// a `100%`-wide box.
pub(crate) fn machine_card_container(theme: &Theme) -> Div {
    div()
        .flex_none()
        .flex()
        .flex_col()
        .min_w_0()
        .mx(px(-spacing::PORTAL_SIDEBAR_MACHINE_PAD))
        .px(px(spacing::PORTAL_SIDEBAR_MACHINE_PAD))
        .pb(px(spacing::PORTAL_SIDEBAR_MACHINE_PAD))
        .rounded(px(radius::PORTAL_SIDEBAR_MACHINE_RADIUS))
        .bg(sidebar_machine_fill(theme))
        .debug_selector(|| "sidebar-machine-card".to_owned())
}

/// Sorts visible agents alphabetically by display name (matching `portal-agent-order.ts:144-160`).
#[cfg(test)]
pub(crate) fn sort_agents_for_display(agents: Vec<&AgentCardModel>) -> Vec<&AgentCardModel> {
    agent_order::sort_agents_with_order(agents, None)
}

/// Resolves `(dot_and_status_tone, host_name_ink, status_label, tone_key)` for a machine row.
///
/// Mirrors `SimplifiedGatewayHeader` (`simplified-gateway-header.tsx:21-27`),
/// `useMachineStatusText` (`new-agent-offers.ts:20-30`), and `portal-sidebar.css:1252-1309,1447-1458`.
pub(crate) fn host_status_presentation(
    status: HostConnectionState,
    theme: &Theme,
) -> (Hsla, Hsla, &'static str, &'static str) {
    match status {
        HostConnectionState::Connected => (
            theme.status_success(),
            theme.text_primary(),
            strings::SHELL_GATEWAY_MENU_CONNECTED,
            "online",
        ),
        HostConnectionState::Connecting => (
            theme.status_working(),
            theme.text_primary(),
            strings::SHELL_GATEWAY_MENU_CONNECTING,
            "pending",
        ),
        HostConnectionState::Disconnected => (
            theme.sidebar_meta(),
            theme.sidebar_meta(),
            strings::SHELL_GATEWAY_MENU_OFFLINE,
            "offline",
        ),
    }
}

/// Builds the `SimplifiedGatewayHeader` row using default [`SidebarStyle::Cards`] geometry.
#[cfg(test)]
pub(crate) fn render_gateway_header(
    h: String,
    s: HostConnectionState,
    open: bool,
    t: &Theme,
    cb: &SidebarActionHandler,
) -> Stateful<Div> {
    render_gateway_header_with_style(h, s, open, SidebarStyle::Cards, t, cb)
}

/// Renders the `Agents` header (with optional host container and `+` action) and stacked cards.
pub fn render_agents_section(
    state: &SidebarState,
    theme: &Theme,
    on_action: impl Fn(SidebarAction, &mut Window, &mut App) + 'static,
) -> Div {
    let handler: SidebarActionHandler = Rc::new(on_action);
    render_agents_section_with_bodies(state, theme, &handler, |_, _| None)
}

fn has_device_row(state: &SidebarState) -> bool {
    let host = state.host_label.as_deref();
    host.is_some_and(|h| !h.trim().is_empty()) || !state.fleet_groups.is_empty()
}

pub(crate) fn render_agents_section_with_bodies(
    state: &SidebarState,
    theme: &Theme,
    handler: &SidebarActionHandler,
    mut build_body: impl FnMut(&AgentCardModel, usize) -> Option<Div>,
) -> Div {
    let collapsed = state.is_section_collapsed(SidebarSection::Agents);
    let gateway_collapsed = state.is_gateway_collapsed();
    let add_button = icon_button(
        "sidebar-new-agent",
        Icon::Plus,
        14.0,
        spacing::PORTAL_TARGET_MIN,
        theme,
    )
    .debug_selector(|| "sidebar-new-agent".to_owned())
    .on_click(on_click_action(handler, SidebarAction::NewAgent));

    let chevron = if collapsed {
        Icon::ChevronRight
    } else {
        Icon::ChevronDown
    };
    let hover_ink = theme.text_secondary();
    let heading_toggle = div()
        .id("sidebar-section-agents")
        .flex_none()
        .min_w_0()
        .flex()
        .items_center()
        .gap(px(4.0))
        .min_h(px(line_height_px::PORTAL_SIDEBAR_LABEL_LINE))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .text_color(theme.sidebar_label())
        .cursor_pointer()
        .hover(move |s| s.text_color(hover_ink))
        .on_click(on_click_action(
            handler,
            SidebarAction::ToggleSection(SidebarSection::Agents),
        ))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(px(font_size::PORTAL_SIDEBAR_LABEL_SIZE))
                .line_height(px(line_height_px::PORTAL_SIDEBAR_LABEL_LINE))
                .font_weight(Theme::weight_regular())
                .child(strings::SIMPLIFIED_AGENTS_AGENTS),
        )
        // Each device row has its own caret, so the header shows none beside one.
        .when(!has_device_row(state), |el| {
            el.child(icon(
                chevron,
                spacing::PORTAL_SIDEBAR_LABEL_GLYPH,
                theme.sidebar_label(),
            ))
        });

    let machine_key = agent_order::machine_order_key(state.connection_id.as_deref());
    let visible_agents = agent_sections::listed(state);
    let agent_count = fleet_group::total_agent_count(visible_agents.len(), state);
    let host_label = state
        .host_label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let has_host = host_label.is_some();
    // What a fold hides still says so on the heading that is left.
    let own = visible_agents.iter().map(|a| a.profile.clone());
    let hidden_wait = if collapsed {
        let fleet = state.fleet_groups.iter();
        let fleet = fleet.flat_map(|g| {
            g.agents
                .iter()
                .map(|r| fleet_group::fleet_row_target_key(g, r))
        });
        waiting::among(state, own.chain(fleet))
    } else if gateway_collapsed && has_host {
        waiting::among(state, own)
    } else {
        None
    };

    let heading_row = div()
        .flex()
        .items_center()
        .w_full()
        .min_w_0()
        .gap(px(4.0))
        .pt(px(spacing::PORTAL_SIDEBAR_LABEL_TOP))
        .pb(px(spacing::PORTAL_SIDEBAR_LABEL_BOTTOM))
        .pl(px(spacing::PORTAL_SIDEBAR_BLEED))
        .pr(px(4.0))
        .child(heading_toggle)
        .children(hidden_wait.map(|a| waiting::dot(a, "sidebar-agents-waiting".to_owned(), theme)))
        .child(drag_spacer().min_h(px(line_height_px::PORTAL_SIDEBAR_LABEL_LINE)))
        .when(agent_count > 0, |el| {
            el.child(render_section_count_pill(agent_count, theme))
        })
        .when(agents_extra::show_agents_chat_plus(state), |el| {
            el.child(agents_extra::render_chat_plus_for(state, theme, handler))
        })
        // `simplified-agent-list.tsx:313`: header `+` only stands in when no machine row is shown.
        .when(!has_host, |el| {
            el.child(div().flex_none().my(px(-4.0)).child(add_button))
        });

    let mut stack = div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .when(has_host, |el| {
            // `.portal-machine-agents` (`portal-sidebar.css:1562-1567`).
            el.py(px(spacing::PORTAL_SIDEBAR_MACHINE_PAD))
                .px(px(spacing::PORTAL_SIDEBAR_AGENT_INSET))
        });
    let gateway_open = !collapsed && !gateway_collapsed;
    if !collapsed && (!has_host || !gateway_collapsed) {
        let has_selected_session = state.has_selected_session();
        let mut prev_had_body = false;
        let mut agent_ids = IdCounter::default();
        let lines = agent_sections::lines(state, theme, handler);
        for (idx, line) in lines.into_iter().enumerate() {
            let agent = match line {
                agent_sections::AgentLine::Agent(agent) => agent,
                agent_sections::AgentLine::Section(header) => {
                    prev_had_body = header.open;
                    stack = stack.child(observe_container(("focus-section", idx).into(), *header));
                    continue;
                }
            };
            let occ = agent_ids.next(&agent.profile);
            let agent_collapsed = state.is_agent_collapsed(&agent.profile);
            let body = build_body(agent, occ);
            let foldable = body.is_some();
            let body_shown = foldable && !agent_collapsed;
            let disclosure = agent_order::agent_chevron_icon(foldable, body_shown)
                .map(|chevron| (chevron, !state.is_searching()));
            let flags = AgentCardFlags::of(state, &agent.profile);
            let bot_chat_focused = match &state.bot_chat_focus {
                crate::model::BotChatFocus::Live(_) => flags.bot_chat_focused,
                crate::model::BotChatFocus::Unset => {
                    is_bot_chat_focused(agent, has_selected_session)
                }
            };
            let collapsed_indicator = (!body_shown && agent.dot_state.has_live_turn())
                .then(|| agent.status_indicator())
                .filter(|kind| !matches!(kind, StatusIndicatorKind::None));
            let card = render_agent_card_inner(
                agent,
                (
                    state.agent_avatars.get(&agent.profile),
                    state
                        .bots
                        .descriptions
                        .get(&agent.profile)
                        .map(String::as_str),
                ),
                AgentCardRenderOpts {
                    bot_chat_focused,
                    outline_visible: !agent_collapsed,
                    collapsed_indicator,
                    style: state.sidebar_style,
                    chat_count_more: state.agent_chat_count_more.contains(&agent.profile),
                    body_shown,
                    flags,
                },
                (disclosure, CardNeeds::of(state, &agent.profile)),
                occ,
                theme,
                handler,
            );
            let card = agent_order::attach_agent_card_dnd(
                card,
                &machine_key,
                &state.bots.run_key(&machine_key, &agent.profile),
                agent,
                state.sidebar_style.metrics().card_border_padding(),
                theme,
                handler,
            );
            // `portal-sidebar.css:1680-1690`: 6px gap between adjacent bare agent groups; 0px
            // when the previous group already renders a padded `.portal-agent-sessions` body.
            let (tell, pointed) = (Rc::clone(handler), agent.profile.clone());
            let group = div()
                .id(item_id("portal-agent-group", &agent.profile, occ))
                .on_hover(move |over, window, cx| {
                    let action = SidebarAction::PointAtAgent(pointed.clone(), *over);
                    tell(action, window, cx);
                })
                .flex_none()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .when(idx > 0 && !prev_had_body, |el| {
                    el.mt(px(spacing::PORTAL_SIDEBAR_CHATS_PAD))
                })
                .child(observe_container(
                    item_id("focus-agent", &agent.profile, occ),
                    card,
                ))
                .when_some(body_shown.then_some(body).flatten(), |el, content| {
                    el.child(content)
                });
            stack = stack.child(group);
            prev_had_body = body_shown;
        }
    }

    let section = div()
        .flex_none()
        .flex()
        .flex_col()
        .min_w_0()
        .debug_selector(|| "sidebar-agents".to_owned())
        .child(observe_container(
            "focus-agents-heading".into(),
            heading_row,
        ));

    let own = if !collapsed && let Some(host) = host_label {
        let card = machine_card_container(theme)
            .child(observe_container(
                "focus-own-gateway".into(),
                render_gateway_header_with_style(
                    host,
                    state.host_status,
                    gateway_open,
                    state.sidebar_style,
                    theme,
                    handler,
                ),
            ))
            .when(gateway_open && !visible_agents.is_empty(), |el| {
                el.child(stack)
            });
        Some(card)
    } else {
        (!collapsed && !visible_agents.is_empty()).then_some(stack)
    };
    fleet_group::append_machines(section, own, state, collapsed, theme, handler)
}

/// Builds `.portal-section-count` (`28e866ada7:portal-sidebar.css:591-603`): `line-height: 1.2`
/// (`14.4px` at `12px`, `20.4px` pill box, `38.4px` header; GPUI `0.3.0` snaps `14.4` to `14.0`
/// at `1x` and `14.5` at `2x`) with `tabular-nums`.
pub(crate) fn render_section_count_pill(agent_count: usize, theme: &Theme) -> Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .min_w(px(23.0))
        .px(px(8.0))
        .py(px(3.0))
        .rounded(px(radius::PORTAL_SIDEBAR_COUNT_RADIUS))
        .bg(theme.sidebar_count_fill())
        .font_features(tabular_nums())
        .text_size(px(font_size::PORTAL_SIDEBAR_CAPTION))
        .line_height(relative(SECTION_COUNT_LINE_HEIGHT))
        .font_weight(Theme::weight_semibold())
        .text_color(theme.text_brand())
        .child(SharedString::from(agent_count.to_string()))
}

pub(crate) fn render_agent_subtitle(profile: String, subtitle: String, color: Hsla) -> Div {
    // 519585b:portal-sidebar.css:9,1744,1768-1772: sentence-case subtitle in `--portal-font-body`.
    div()
        .min_w_0()
        .truncate()
        .font_family(wings_ui::faces::body())
        .text_size(px(font_size::PORTAL_SIDEBAR_CAPTION))
        .line_height(relative(AGENT_TEXT_LINE_HEIGHT))
        .font_weight(Theme::weight_regular())
        .text_color(color)
        .debug_selector(move || format!("portal-agent-subtitle-{profile}"))
        .child(SharedString::from(subtitle))
}

/// Renders a single Portal agent card using `Icon::AgentRobot` inside a circular avatar tile.
pub fn render_agent_card(
    agent: &AgentCardModel,
    index: usize,
    theme: &Theme,
    on_action: impl Fn(SidebarAction, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let handler: SidebarActionHandler = Rc::new(on_action);
    render_agent_card_with_handler(agent, None, index, theme, &handler)
}

pub(crate) fn render_agent_card_with_handler(
    agent: &AgentCardModel,
    avatar: Option<&AgentAvatarSpec>,
    index: usize,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    render_agent_card_styled(agent, avatar, agent.is_bot, None, index, theme, handler)
}

/// Display flags passed to [`render_agent_card_with_opts`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct AgentCardRenderOpts {
    pub(crate) bot_chat_focused: bool,
    pub(crate) outline_visible: bool,
    pub(crate) collapsed_indicator: Option<StatusIndicatorKind>,
    pub(crate) style: SidebarStyle,
    pub(crate) chat_count_more: bool,
    pub(crate) body_shown: bool,
    pub(crate) flags: AgentCardFlags,
}

/// Resolves the 1px border token for an agent card.
///
/// When `outline_visible` is `true` (`open && deviceOpen`, matching
/// `28e866ada7:portal-agent-groups.tsx:247,326-328,814` and
/// `portal-sidebar-motion.ts:364-368,398-404`), the SVG `.portal-agent-outline rect`
/// (`stroke: var(--portal-text-brand)` at `opacity: 0.60`) replaces the card's resting CSS
/// `outline` rule (`portal-sidebar.css:1593-1610`).
pub(crate) fn agent_card_border_color(
    agent: &AgentCardModel,
    bot_chat_focused: bool,
    outline_visible: bool,
    theme: &Theme,
) -> Hsla {
    if outline_visible {
        return theme.text_brand().opacity(AGENT_OUTLINE_OPACITY);
    }
    if agent.selected {
        if bot_chat_focused {
            theme.token_color(
                "portal-sidebar-agent-rule-bot",
                colors::PORTAL_SIDEBAR_AGENT_RULE_BOT,
            )
        } else {
            theme.token_color(
                "portal-sidebar-agent-rule-open",
                colors::PORTAL_SIDEBAR_AGENT_RULE_OPEN,
            )
        }
    } else {
        theme.token_color(
            "portal-sidebar-agent-rule",
            colors::PORTAL_SIDEBAR_AGENT_RULE,
        )
    }
}

pub(crate) fn render_agent_card_styled(
    agent: &AgentCardModel,
    avatar: Option<&AgentAvatarSpec>,
    bot_chat_focused: bool,
    collapsed_indicator: Option<StatusIndicatorKind>,
    index: usize,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    render_agent_card_with_opts(
        agent,
        avatar,
        AgentCardRenderOpts {
            bot_chat_focused,
            outline_visible: false,
            collapsed_indicator,
            ..AgentCardRenderOpts::default()
        },
        index,
        theme,
        handler,
    )
}

pub(crate) fn render_agent_card_with_opts(
    agent: &AgentCardModel,
    avatar: Option<&AgentAvatarSpec>,
    opts: AgentCardRenderOpts,
    index: usize,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    let foldable = agent.project_count > 0 || agent.active_chat_count > 0;
    let disclosure = agent_order::agent_chevron_icon(foldable, true).map(|icon| (icon, false));
    let needs = CardNeeds::none(&agent.profile);
    render_agent_card_inner(
        agent,
        (avatar, None),
        opts,
        (disclosure, needs),
        index,
        theme,
        handler,
    )
}

fn render_agent_card_inner(
    agent: &AgentCardModel,
    (avatar, description): (Option<&AgentAvatarSpec>, Option<&str>),
    opts: AgentCardRenderOpts,
    (disclosure, needs): (Option<(Icon, bool)>, CardNeeds),
    index: usize,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    let AgentCardRenderOpts {
        bot_chat_focused,
        outline_visible,
        collapsed_indicator,
        style,
        chat_count_more,
        body_shown,
        flags,
    } = opts;
    let metrics = style.metrics();
    let card_bg = agent_card_gradient_for(agent, bot_chat_focused, theme, None);
    let hover_bg = agent_card_gradient_for(
        agent,
        bot_chat_focused,
        theme,
        Some(theme.token_color(
            "portal-sidebar-agent-hover",
            colors::PORTAL_SIDEBAR_AGENT_HOVER,
        )),
    );
    let card_border = agent_card_border_color(agent, bot_chat_focused, outline_visible, theme);
    let subtitle_color = if agent.selected {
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
    let tile = render_sized_avatar_tile(agent, avatar, metrics, theme);
    let profile_for_card = agent.profile.clone();
    let title = agent_order::agent_display_label(agent).to_owned();
    let caret_color = if agent.selected {
        subtitle_color
    } else {
        theme.text_tertiary()
    };
    let (subtitle, spoken_subtitle) = agent_card::resting_subtitle(
        metrics.single_line_agent,
        condensed_chat_count(agent.active_chat_count, chat_count_more),
        description,
        agent.subtitle_with_more(chat_count_more),
    );
    let (pad_y, pad_l, pad_r) = metrics.card_border_padding();

    let open = needs.open.clone();
    let card = div()
        .id(item_id("portal-agent-card", &agent.profile, index))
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
            el.shadow(agent_card_dark_shadows(theme))
        })
        .when(!flags.opening, Styled::cursor_pointer)
        .hover(move |s| s.bg(hover_bg))
        .group(AGENT_CARD_GROUP)
        .debug_selector(move || format!("portal-agent-card-{profile_for_card}"))
        .child(AgentCardRow {
            target: agent.profile.clone(),
            selector: agent.profile.clone(),
            index,
            label: title,
            machine: None,
            tile,
            subtitle,
            spoken_subtitle,
            subtitle_color,
            indicator: collapsed_indicator,
            needs,
            controls_color: caret_color,
            disclosure,
            expanded: body_shown,
            flags,
            grounds: agent_card_grounds(agent, bot_chat_focused, theme),
            metrics,
            theme: *theme,
            handler: Rc::clone(handler),
        });
    agents_extra::with_card_clicks(card, &agent.profile, open, flags.opening, handler)
}

#[cfg(test)]
#[path = "agents_tests.rs"]
mod tests;
