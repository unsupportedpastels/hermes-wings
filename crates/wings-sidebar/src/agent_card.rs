//! What an agent card holds: its texture, chat button, and hover/focus controls.
//!
//! Mirrors `AgentCard` (`portal-agent-groups.tsx:225-430`) and `portal-sidebar.css:1626-1920`. The
//! three-dot button and `+` show while the pointer is over the card, keyboard focus is inside it, or
//! its menu is open. They stay `invisible` (not transparent) at rest, since GPUI keeps a transparent
//! element clickable.

use std::cell::Cell;
use std::rc::Rc;
use wings_ui::scale::px;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};

use gpui::{
    AnyView, App, AppContext, Bounds, ClickEvent, Context, Div, Entity, FocusHandle, Hsla,
    InteractiveElement, IntoElement, KeyDownEvent, MouseButton, ParentElement, Pixels, Render,
    RenderOnce, Role, SharedString, Stateful, StatefulInteractiveElement, Styled, Svg, Window, div,
    prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{colors, font_size, line_height_px, radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::{icon, spinner};

use super::agent_card_texture::{CardGround, card_texture};
use super::{AGENT_CARD_BORDER_PX, agent_card_gradient_stops_for};
use crate::fleet_state::FleetAction;
use crate::model::{
    AgentCardModel, SidebarAction, SidebarActionHandler, StatusIndicatorKind,
    decode_fleet_agent_target, item_id,
};
use crate::style::{SidebarStyleMetrics, render_agent_card_text};
use crate::waiting::{self, CardNeeds};

/// Hover group shared by a card and its controls.
pub(crate) const AGENT_CARD_GROUP: &str = "portal-agent-card";
const ACTION_GROUP: &str = "portal-agent-card-action";
const CARD_UI_KEY: &str = "portal-agent-card-ui";
/// `svg { width: 0.875rem }` (`portal-sidebar.css:1814-1817`).
const ACTION_ICON_PX: f32 = 14.0;
/// The heading's `gap: 0.125rem`, added to each control's own leading margin.
const HEADING_GAP_PX: f32 = 2.0;
const FOCUS_RING_PX: f32 = 2.0;
/// Space between two neighbors on the card: heading gap plus `--portal-sidebar-agent-action-gap`.
const ACTION_GAP_PX: f32 = HEADING_GAP_PX + spacing::PORTAL_SIDEBAR_AGENT_ACTION_GAP;

/// Focus handles and pointer state shared by the elements of one card.
struct AgentCardUi {
    chat: FocusHandle,
    menu: FocusHandle,
    new_chat: FocusHandle,
    collapse: FocusHandle,
    hovered: bool,
    /// The press that is about to click the three-dot button also closed its menu.
    closed_by_press: Rc<Cell<bool>>,
    menu_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl AgentCardUi {
    fn focus_visible_within(&self, window: &Window) -> bool {
        window.last_input_was_keyboard()
            && [&self.chat, &self.menu, &self.new_chat, &self.collapse]
                .iter()
                .any(|handle| handle.is_focused(window))
    }
}

fn card_ui(window: &mut Window, cx: &mut App) -> Entity<AgentCardUi> {
    window.use_keyed_state(CARD_UI_KEY, cx, |_, cx| {
        let stop = |cx: &mut Context<AgentCardUi>| cx.focus_handle().tab_index(0).tab_stop(true);
        AgentCardUi {
            chat: stop(cx),
            menu: stop(cx),
            new_chat: stop(cx),
            collapse: stop(cx),
            hovered: false,
            closed_by_press: Rc::default(),
            menu_bounds: Rc::default(),
        }
    })
}

struct AgentTip {
    label: SharedString,
    theme: Theme,
}

impl Render for AgentTip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let theme = &self.theme;
        div()
            .debug_selector(|| "portal-agent-card-tip".to_owned())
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
            .child(self.label.clone())
    }
}

fn agent_tip(
    label: impl Into<SharedString>,
    theme: &Theme,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let (label, theme) = (label.into(), *theme);
    move |_, cx| {
        let label = label.clone();
        cx.new(|_| AgentTip { label, theme }).into()
    }
}

/// The card's grounds at rest and under the pointer; the texture dodges into both.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct AgentCardGrounds {
    pub(crate) rest: CardGround,
    pub(crate) hover: CardGround,
}

/// Resolves the grounds a card's background paints, for its texture layer.
pub(crate) fn agent_card_grounds(
    agent: &AgentCardModel,
    bot_chat_focused: bool,
    theme: &Theme,
) -> AgentCardGrounds {
    let ground = |wash| {
        let (angle, from, to) = agent_card_gradient_stops_for(agent, bot_chat_focused, theme, wash);
        CardGround { angle, from, to }
    };
    let wash = theme.token_color(
        "portal-sidebar-agent-hover",
        colors::PORTAL_SIDEBAR_AGENT_HOVER,
    );
    AgentCardGrounds {
        rest: ground(None),
        hover: ground(Some(wash)),
    }
}

/// The card's content row: avatar and text (the chat button), then its controls.
#[derive(IntoElement)]
pub(crate) struct AgentCardRow {
    /// Profile, or encoded fleet key for an agent on another machine.
    pub(crate) target: String,
    /// Suffix of this card's debug selectors.
    pub(crate) selector: String,
    pub(crate) index: usize,
    pub(crate) label: String,
    /// Machine named beside the agent in accessible labels, when it is not this one.
    pub(crate) machine: Option<String>,
    pub(crate) tile: Div,
    pub(crate) subtitle: Option<String>,
    /// Full accessible subtitle read by screen readers (in Slim/Rows this stays the whole
    /// fallback summary while `subtitle` shows only the bare chat count).
    pub(crate) spoken_subtitle: Option<String>,
    pub(crate) subtitle_color: Hsla,
    pub(crate) indicator: Option<StatusIndicatorKind>,
    pub(crate) needs: CardNeeds,
    pub(crate) controls_color: Hsla,
    /// Disclosure glyph and whether it can be used (a search holds cards open).
    pub(crate) disclosure: Option<(Icon, bool)>,
    pub(crate) expanded: bool,
    pub(crate) flags: AgentCardFlags,
    pub(crate) grounds: AgentCardGrounds,
    pub(crate) metrics: SidebarStyleMetrics,
    pub(crate) theme: Theme,
    pub(crate) handler: SidebarActionHandler,
}

/// Computes `(visible_subtitle, spoken_subtitle)` for an agent card at rest, mirroring Hermes
/// Desktop `584faae` `simplified-bot-chat-row.tsx:44-60` (`restingSubtitle`).
///
/// In condensed styles (`Slim` and `Rows`, `single_line == true`), only the bare chat `count` is
/// shown visually while screen readers hear the full `fallback` summary. In `Cards` style, a
/// non-empty trimmed roster `description` replaces `fallback` both visually and for screen readers.
pub(crate) fn resting_subtitle(
    single_line: bool,
    count: Option<String>,
    description: Option<&str>,
    fallback: String,
) -> (Option<String>, Option<String>) {
    if single_line {
        return (count, Some(fallback));
    }
    let line = description
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or(fallback, str::to_owned);
    (Some(line.clone()), Some(line))
}

/// Live state of a card's controls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct AgentCardFlags {
    pub(crate) menu_open: bool,
    pub(crate) creating: bool,
    pub(crate) opening: bool,
    pub(crate) bot_chat_focused: bool,
}

impl AgentCardFlags {
    /// Reads the flags for the card keyed by `target`.
    pub(crate) fn of(state: &crate::model::SidebarState, target: &str) -> Self {
        let menu = state.gateway_menu.as_ref();
        Self {
            menu_open: menu
                .is_some_and(|m| m.from_button && m.agent_key.as_deref() == Some(target)),
            creating: state.creating_agent_chat.as_deref() == Some(target),
            opening: state.opening_agent_chat.as_deref() == Some(target),
            bot_chat_focused: matches!(
                &state.bot_chat_focus,
                crate::model::BotChatFocus::Live(Some(active)) if active == target
            ),
        }
    }
}

impl AgentCardRow {
    fn qualified_label(&self) -> String {
        match self.machine.as_deref().filter(|m| !m.is_empty()) {
            Some(machine) => format!("{} ({machine})", self.label),
            None => self.label.clone(),
        }
    }

    /// A 24px control with no fill of its own; only its glyph answers the pointer.
    fn control(&self, name: &'static str, focus: &FocusHandle, glyph: Svg) -> Stateful<Div> {
        let over = self.theme.text_primary();
        let ring = self.theme.focus_ring();
        let selector = format!("{name}-{}", self.selector);
        div()
            .id(item_id(name, &self.target, self.index))
            .group(ACTION_GROUP)
            .track_focus(focus)
            .role(Role::Button)
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .size(px(spacing::PORTAL_TARGET_MIN))
            .rounded(px(radius::PORTAL_RADIUS_CONTROL))
            .focus_visible(move |s| s.border(px(FOCUS_RING_PX)).border_color(ring))
            // A press leaves focus where it was, and neither selects nor drags the card.
            .on_any_mouse_down(|_, window, _| window.prevent_default())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                // Named on the glyph: a hidden control draws no children, so tests can tell.
                div()
                    .flex_none()
                    .debug_selector(move || selector)
                    .child(glyph.group_hover(ACTION_GROUP, move |s| s.text_color(over))),
            )
    }

    fn glyph(&self, kind: Icon) -> Svg {
        icon(kind, ACTION_ICON_PX, self.controls_color)
    }

    /// Texture and focus ring over the whole card, painted under the content.
    fn backdrop(&self, ui: &Entity<AgentCardUi>, ring: bool) -> Stateful<Div> {
        let (pad_y, pad_l, pad_r) = self.metrics.card_border_padding();
        let reach = |pad: f32| px(-pad - AGENT_CARD_BORDER_PX);
        let ui = ui.clone();
        div()
            .id("portal-agent-card-backdrop")
            // wings:allow-absolute: card texture under the content (portal-sidebar.css:1659-1670)
            .absolute()
            .top(reach(pad_y))
            .bottom(reach(pad_y))
            .left(reach(pad_l))
            .right(reach(pad_r))
            .on_hover(move |hovered, _, cx| {
                let hovered = *hovered;
                ui.update(cx, |ui, cx| {
                    ui.hovered = hovered;
                    cx.notify();
                });
            })
            .child(card_texture(
                self.grounds.rest,
                self.grounds.hover,
                &self.theme,
            ))
            .when(ring, |el| {
                el.debug_selector(|| "portal-agent-card-focus-ring".to_owned())
                    .border(px(FOCUS_RING_PX))
                    .rounded(px(radius::PORTAL_SIDEBAR_AGENT_RADIUS))
                    .border_color(self.theme.focus_ring())
            })
    }

    fn menu_button(&self, ui: &AgentCardUi) -> Stateful<Div> {
        let open = self.flags.menu_open;
        let (handler, target) = (Rc::clone(&self.handler), self.target.clone());
        let (press, click) = (
            Rc::clone(&ui.closed_by_press),
            Rc::clone(&ui.closed_by_press),
        );
        let bounds = Rc::clone(&ui.menu_bounds);
        self.control(
            "portal-agent-menu-trigger",
            &ui.menu,
            self.glyph(Icon::MoreVertical),
        )
        .aria_label(format!(
            "{}: {}",
            strings::REDESIGN_HIDDEN_AGENT_ACTIONS,
            self.qualified_label()
        ))
        .aria_expanded(open)
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, move |_, _, _| press.set(open))
        .on_click(move |event: &ClickEvent, window, cx| {
            cx.stop_propagation();
            // Pressing outside an open menu closes it, so this click was its closing half.
            if click.take() && matches!(event, ClickEvent::Mouse(_)) {
                return;
            }
            let anchor = bounds
                .get()
                .map_or_else(|| event.position(), |b| b.bottom_right());
            handler(
                SidebarAction::OpenAgentActions(target.clone(), anchor),
                window,
                cx,
            );
        })
    }

    fn new_chat_button(&self, ui: &AgentCardUi) -> Stateful<Div> {
        let creating = self.flags.creating;
        let (handler, target) = (Rc::clone(&self.handler), self.target.clone());
        let glyph = if creating {
            spinner(ACTION_ICON_PX, self.controls_color)
        } else {
            self.glyph(Icon::Plus)
        };
        self.control("portal-agent-new", &ui.new_chat, glyph)
            .aria_label(format!(
                "{}: {}",
                strings::REDESIGN_HIDDEN_AGENT_NEW_CHAT,
                self.label
            ))
            .timed_tooltip(
                TipKind::Instant,
                agent_tip(strings::REDESIGN_HIDDEN_AGENT_NEW_CHAT, &self.theme),
            )
            .when(!creating, Styled::cursor_pointer)
            .on_click(move |event: &ClickEvent, window, cx| {
                cx.stop_propagation();
                // One chat per gesture: the rest of a double click asks for nothing new.
                if creating || event.click_count() > 1 {
                    return;
                }
                let modifiers = event.modifiers();
                let action = if modifiers.platform || modifiers.control {
                    SidebarAction::NewChatTabForAgent(target.clone())
                } else {
                    SidebarAction::NewChatForAgent(target.clone())
                };
                handler(action, window, cx);
            })
    }

    fn collapse_button(&self, ui: &AgentCardUi) -> Option<Stateful<Div>> {
        let (chevron, usable) = self.disclosure?;
        let verb = if self.expanded {
            strings::COMMON_COLLAPSE
        } else {
            strings::COMMON_EXPAND
        };
        let label = format!("{verb}: {}", self.label);
        let tip = if usable {
            label.clone()
        } else {
            strings::SIMPLIFIED_AGENTS_CLEAR_SEARCH_TO_COLLAPSE.to_owned()
        };
        let (handler, target) = (Rc::clone(&self.handler), self.target.clone());
        let margin = self.metrics.caret_margin_y();
        Some(
            self.control("portal-agent-collapse", &ui.collapse, self.glyph(chevron))
                .aria_label(label)
                .aria_expanded(self.expanded)
                .timed_tooltip(TipKind::Instant, agent_tip(tip, &self.theme))
                .when(margin != 0.0, |el| el.my(px(margin)))
                .when(usable, |el| {
                    el.cursor_pointer().on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        let action = if decode_fleet_agent_target(&target).is_some() {
                            SidebarAction::Fleet(FleetAction::ToggleAgent(target.clone()))
                        } else {
                            SidebarAction::ToggleAgent(target.clone())
                        };
                        handler(action, window, cx);
                    })
                })
                // A held disclosure still takes the click, as main's disabled button does.
                .when(!usable, |el| el.on_click(|_, _, cx| cx.stop_propagation())),
        )
    }
}

/// `Tab` and `Shift+Tab` walk the cards' controls; Wings has no global focus traversal.
pub fn walk_focus(event: &KeyDownEvent, window: &mut Window, cx: &mut App) -> bool {
    let m = event.keystroke.modifiers;
    if event.keystroke.key != "tab" || m.control || m.alt || m.platform || m.function {
        return false;
    }
    if m.shift {
        window.focus_prev(cx);
    } else {
        window.focus_next(cx);
    }
    cx.stop_propagation();
    true
}

impl RenderOnce for AgentCardRow {
    fn render(mut self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let entity = card_ui(window, cx);
        let ui = entity.read(cx);
        let ring = window.last_input_was_keyboard() && ui.chat.is_focused(window);
        let backdrop = self.backdrop(&entity, ring);
        let held = self.flags.menu_open || ui.focus_visible_within(window);
        let condensed = self.metrics.single_line_agent;
        let shown = held || ui.hovered;
        let margin = px(self.metrics.caret_margin_y());

        // Condensed cards stand the two controls over the count, which steps aside for them.
        let pair_gap = if condensed {
            spacing::PORTAL_SIDEBAR_AGENT_ACTION_GAP
        } else {
            ACTION_GAP_PX
        };
        let pair_width = 2.0 * spacing::PORTAL_TARGET_MIN + pair_gap;
        let step_aside = condensed && shown;
        let reveal = |el: Stateful<Div>, on: bool| {
            el.when(!on, |el| {
                el.invisible()
                    .group_hover(AGENT_CARD_GROUP, |s| s.visible())
            })
        };
        let bounds = Rc::clone(&ui.menu_bounds);
        let pair = div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(pair_gap))
            .when(condensed, |el| {
                el.ml(px(-pair_width - ACTION_GAP_PX)).my(margin)
            })
            .on_children_prepainted(move |children, _, _| bounds.set(children.first().copied()))
            .child(reveal(self.menu_button(ui), held))
            .child(reveal(
                self.new_chat_button(ui),
                held || self.flags.creating,
            ));

        let waits = self.needs.waits.take();
        let said = waits.as_ref().map(|(_, words)| words.clone());
        let spoken_sub = said
            .as_deref()
            .or(self.spoken_subtitle.as_deref())
            .or(self.subtitle.as_deref());
        let spoken = match spoken_sub {
            Some(subtitle) => format!("{}, {subtitle}", self.qualified_label()),
            None => self.qualified_label(),
        };
        let (handler, open) = (Rc::clone(&self.handler), self.needs.open.clone());
        let selector = format!("portal-agent-chat-{}", self.selector);
        if let Some((attention, words)) = waits {
            self.indicator = Some(StatusIndicatorKind::NeedsInputDot);
            if !condensed {
                self.subtitle = Some(words);
                self.subtitle_color = waiting::ink(attention, &self.theme);
            }
        }
        let text = render_agent_card_text(
            &self.selector,
            self.label.clone(),
            self.subtitle.take().filter(|_| !step_aside),
            self.subtitle_color,
            self.indicator.filter(|_| !step_aside),
            self.metrics,
            &self.theme,
        );
        let opening = self.flags.opening;
        let tile = if opening {
            let loading_sel = format!("portal-agent-loading-{}", self.selector);
            div()
                .flex_none()
                .size(px(self.metrics.avatar_px))
                .flex()
                .items_center()
                .justify_center()
                .debug_selector(move || loading_sel)
                .child(spinner(ACTION_ICON_PX, self.controls_color))
        } else {
            std::mem::replace(&mut self.tile, div())
        };
        let chat = div()
            .id(item_id("portal-agent-chat", &self.target, self.index))
            .debug_selector(move || selector)
            .track_focus(&ui.chat)
            .role(Role::Button)
            .aria_label(spoken)
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(self.metrics.agent_gap))
            .on_any_mouse_down(|_, window, _| window.prevent_default())
            // The pointer's click belongs to the whole card; this one is the keyboard's.
            .when(!opening, |el| {
                el.on_click(move |event: &ClickEvent, window, cx| {
                    if matches!(event, ClickEvent::Keyboard(_)) {
                        handler(open.clone(), window, cx);
                    }
                })
            })
            .child(tile)
            .child(text.when(step_aside, |el| el.pr(px(pair_width))));

        div()
            .flex_1()
            .self_stretch()
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(ACTION_GAP_PX))
            .on_key_down(|event, window, cx| {
                walk_focus(event, window, cx);
            })
            .child(backdrop)
            .child(chat)
            .child(pair)
            .map(|el| match self.collapse_button(ui) {
                Some(caret) => el.child(caret),
                // Condensed counts end on one edge whether or not a card folds.
                None if condensed => el.child(div().flex_none().w(px(spacing::PORTAL_TARGET_MIN))),
                None => el,
            })
    }
}

#[cfg(test)]
#[path = "agent_card_tests.rs"]
pub(crate) mod tests;
