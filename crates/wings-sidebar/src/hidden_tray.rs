//! The hidden agents at the foot of the sidebar (`portal-hidden-agents.tsx`): folded to start
//! with, the ones that need the user first, and a dot on the heading that shows in every state.

use gpui::{
    App, Div, Hsla, InteractiveElement, MouseButton, ParentElement, Role, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, relative,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_protocol::core::elsewhere::Attention;
use wings_tokens::generated::{colors, font_size, radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::scale::px;

use crate::agents::agents_extra::{hidden_agent_entries, right_click};
use crate::context_menu::gateway_menu::{ProfileMenuAction, ProfileMenuKind};
use crate::model::{SidebarAction, SidebarActionHandler, SidebarState, item_id, on_click_action};
use crate::waiting::{self, dot, ink, pip, wording};

/// Marks the tray as opened among the folds this computer remembers; it starts folded.
pub const HIDDEN_TRAY_OPEN: &str = "hidden-agents-open";

const TRAY_ID: &str = "sidebar-hidden-agents";
const ROW_GROUP: &str = "sidebar-hidden-row";
/// `calc(bleed + 0.625rem)` and `calc(bleed + 0.6875rem)`.
const HEADING_PAD: f32 = spacing::PORTAL_SIDEBAR_BLEED + 10.0;
const ROW_PAD: f32 = spacing::PORTAL_SIDEBAR_BLEED + 11.0;
const GAP: f32 = 8.0;
const ICON_PX: f32 = 16.0;
const SHOW_HEIGHT: f32 = 26.0;
const SHOW_PAD: f32 = 10.0;
const HAIRLINE: f32 = 0.5;
const FOCUS_RING_PX: f32 = 2.0;
/// `color-mix(…, 9%, transparent)` behind an agent that needs the user.
const TINT: f32 = 0.09;

struct HiddenAgent {
    key: String,
    /// Its machine cannot be heard, so it may be waiting without anyone knowing.
    unknown: bool,
    /// What it wants, in words.
    status: Option<String>,
    /// What a click does.
    open: SidebarAction,
    label: String,
    attention: Option<Attention>,
}

/// The hidden agents, the most urgent first and otherwise in their usual order.
fn hidden_agents(state: &SidebarState) -> Vec<HiddenAgent> {
    let mut agents: Vec<HiddenAgent> = hidden_agent_entries(state)
        .into_iter()
        .map(|(key, label)| {
            let attention = state.agent_attention.get(&key).copied();
            let unknown = attention.is_none() && waiting::is_unknown(state, &key);
            HiddenAgent {
                attention,
                unknown,
                status: attention
                    .map(|a| waiting::words(state, &key, a))
                    .or_else(|| unknown.then(|| strings::BOTS_ROSTER_STATUS_UNKNOWN.to_owned())),
                open: waiting::open_action(state, &key),
                key,
                label,
            }
        })
        .collect();
    // `None` sorts first by itself.
    agents.sort_by_key(|a| (a.attention.is_none(), a.attention, !a.unknown));
    agents
}

/// The tray, or `None` while nothing is hidden or a search is on.
pub(crate) fn render_hidden_tray(
    state: &SidebarState,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Option<Div> {
    if state.is_searching() {
        return None;
    }
    let agents = hidden_agents(state);
    let summary = Summary {
        attention: agents.first()?.attention,
        unknown: agents.iter().any(|a| a.unknown),
    };
    let open = state.bots.folded.contains(HIDDEN_TRAY_OPEN);
    let rows = div()
        .id("sidebar-hidden-agents-rows")
        .flex_shrink(1.0)
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .children(
            agents
                .iter()
                .enumerate()
                .map(|(at, agent)| row(agent, at, state, theme, handler)),
        );
    Some(
        div()
            .debug_selector(|| TRAY_ID.to_owned())
            .flex_none()
            .flex()
            .flex_col()
            .mx(px(spacing::PORTAL_SIDEBAR_GUTTER))
            .min_w_0()
            .max_h(relative(0.5))
            .border_t_1()
            .border_color(theme.color(colors::UI_STROKE_TERTIARY))
            .py(px(GAP))
            .child(heading(agents.len(), summary, open, theme, handler))
            .when(open, |el| el.child(rows)),
    )
}

/// What the heading says for the list below it.
#[derive(Clone, Copy)]
struct Summary {
    attention: Option<Attention>,
    unknown: bool,
}

impl Summary {
    /// A list is only calm when every agent in it can be heard.
    fn text(self) -> Option<&'static str> {
        let unknown = self.unknown.then_some(strings::BOTS_ROSTER_STATUS_UNKNOWN);
        self.attention.map(wording).or(unknown)
    }

    fn mark(self, theme: &Theme) -> Option<Stateful<Div>> {
        let name = "sidebar-hidden-agents-dot".to_owned();
        match self.attention {
            Some(attention) => Some(dot(attention, name, theme)),
            None => self.text().map(|text| {
                pip(
                    theme.sidebar_meta(),
                    text,
                    "sidebar-hidden-agents-unknown".to_owned(),
                )
            }),
        }
    }
}

fn heading(
    count: usize,
    summary: Summary,
    open: bool,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    let (hover, ring) = (theme.text_secondary(), theme.focus_ring());
    let ink = if open { hover } else { theme.sidebar_label() };
    let chevron = if open {
        Icon::ChevronDown
    } else {
        Icon::ChevronRight
    };
    let name = match summary.text() {
        Some(summary) => format!(
            "{}, {}",
            strings::REDESIGN_HIDDEN_AGENT_HIDDEN_AGENTS,
            summary
        ),
        None => strings::REDESIGN_HIDDEN_AGENT_HIDDEN_AGENTS.to_owned(),
    };
    let fold = ProfileMenuAction {
        connection_id: None,
        profile: None,
        kind: ProfileMenuKind::FoldSection(HIDDEN_TRAY_OPEN.to_owned()),
    };
    div()
        .id("sidebar-hidden-agents-header")
        .debug_selector(|| "sidebar-hidden-agents-header".to_owned())
        .role(Role::Button)
        .aria_label(name)
        .aria_expanded(open)
        .tab_index(0)
        .flex_none()
        .flex()
        .items_center()
        .w_full()
        .min_w_0()
        .gap(px(GAP))
        .min_h(px(spacing::PORTAL_SIDEBAR_ROW))
        .px(px(HEADING_PAD))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .bg(theme.color(colors::PORTAL_SIDEBAR_BACKGROUND))
        .text_color(ink)
        .cursor_pointer()
        .hover(move |s| s.text_color(hover))
        .focus_visible(move |s| s.border(px(FOCUS_RING_PX)).border_color(ring))
        .on_click(on_click_action(handler, SidebarAction::ProfileMenu(fold)))
        .child(icon(Icon::EyeOff, ICON_PX, ink))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_center()
                .child(strings::REDESIGN_HIDDEN_AGENT_HIDDEN_AGENTS),
        )
        .children(summary.mark(theme))
        .child(
            div()
                .flex_none()
                .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
                .text_color(theme.sidebar_meta())
                .child(count.to_string()),
        )
        .child(icon(chevron, ICON_PX, ink))
}

fn row(
    agent: &HiddenAgent,
    at: usize,
    state: &SidebarState,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    let (key, attention) = (&agent.key, agent.attention);
    let selector = format!("{ROW_GROUP}-{key}");
    let group = SharedString::new_static(ROW_GROUP);
    let tint = attention
        .filter(|a| *a <= Attention::Failed)
        .map(|a| ink(a, theme));
    let hover = theme.sidebar_hover();
    div()
        .id(item_id("sidebar-hidden-agent-row", key, at))
        .debug_selector(move || selector)
        .group(group.clone())
        .relative()
        .flex()
        .items_center()
        .w_full()
        .min_w_0()
        .gap(px(GAP))
        .min_h(px(crate::density::row_height(
            false,
            state.sidebar_style.metrics().chat_row_h,
            theme,
        )))
        .pl(px(ROW_PAD))
        .pr(px(spacing::PORTAL_SIDEBAR_BLEED))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .when_some(tint, |el, ink| el.bg(ink.opacity(TINT)))
        .hover(move |s| s.bg(hover))
        .on_mouse_down(MouseButton::Right, right_click(handler, key))
        .child(open_button(agent, at, tint, theme, handler))
        .children(attention.map(|a| {
            div()
                .flex_none()
                .group_hover(group.clone(), |s| s.opacity(0.0))
                .child(dot(a, format!("sidebar-hidden-dot-{key}"), theme))
        }))
        .child(show_button(agent, at, group, theme, handler))
}

/// The agent's name, which opens its chat, over what it wants.
fn open_button(
    agent: &HiddenAgent,
    at: usize,
    tint: Option<Hsla>,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    let ring = theme.focus_ring();
    let status = agent.status.clone();
    let name = match &status {
        Some(status) => format!("{}, {status}", agent.label),
        None => agent.label.clone(),
    };
    let ink = if agent.attention.is_some() {
        theme.text_primary()
    } else {
        theme.text_secondary()
    };
    let open = on_click_action(handler, agent.open.clone());
    div()
        .id(item_id("sidebar-hidden-agent-open", &agent.key, at))
        .role(Role::Button)
        .aria_label(name)
        .tab_index(0)
        .flex_1()
        .min_w_0()
        .min_h(px(SHOW_HEIGHT))
        .flex()
        .flex_col()
        .justify_center()
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .text_color(ink)
        .cursor_pointer()
        .focus_visible(move |s| s.border(px(FOCUS_RING_PX)).border_color(ring))
        .on_click(open)
        .child(
            div()
                .truncate()
                .font_weight(Theme::weight_semibold())
                .child(agent.label.clone()),
        )
        .children(status.map(|status| {
            div()
                .truncate()
                .text_size(px(font_size::PORTAL_SIDEBAR_CAPTION))
                .text_color(tint.unwrap_or_else(|| theme.sidebar_meta()))
                .child(status)
        }))
}

/// Puts the agent back in the list. Beside a dot it waits for the pointer or the keyboard.
fn show_button(
    agent: &HiddenAgent,
    at: usize,
    group: SharedString,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    let (press, ring) = (theme.sidebar_press(), theme.focus_ring());
    let show = SidebarAction::SetAgentHidden(agent.key.clone(), false);
    let show = on_click_action(handler, show);
    let selector = format!("sidebar-hidden-show-{}", agent.key);
    div()
        .id(item_id("sidebar-hidden-agent-show", &agent.key, at))
        .debug_selector(move || selector)
        .role(Role::Button)
        .aria_label(format!(
            "{}: {}",
            strings::REDESIGN_HIDDEN_AGENT_SHOW,
            agent.label
        ))
        .tab_index(0)
        .flex_none()
        .flex()
        .items_center()
        .min_h(px(SHOW_HEIGHT))
        .px(px(SHOW_PAD))
        .border(px(HAIRLINE))
        .border_color(theme.color(colors::PORTAL_RAW_INK_10))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .bg(theme.sidebar_card())
        .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
        .text_color(theme.text_primary())
        .cursor_pointer()
        .hover(move |s| s.bg(press))
        .when(agent.attention.is_some(), |el| {
            el.absolute()
                .right(px(spacing::PORTAL_SIDEBAR_BLEED))
                .opacity(0.0)
                .group_hover(group, |s| s.opacity(1.0))
        })
        .focus_visible(move |s| s.opacity(1.0).border_color(ring))
        .on_mouse_down(MouseButton::Left, |_, _: &mut Window, cx: &mut App| {
            cx.stop_propagation();
        })
        .on_click(move |event, window, cx| {
            cx.stop_propagation();
            show(event, window, cx);
        })
        .child(strings::REDESIGN_HIDDEN_AGENT_SHOW)
}

#[cfg(test)]
#[path = "hidden_tray_tests.rs"]
mod tests;
