//! GPUI section builders for the Portal right-hand Overview panel:
//! Agent identity card (plus capability-gated Screen subsection),
//! Routines section (with connection-gated `+` button and toggle switches),
//! and chat-scoped Items section (with kind-gated filter pills).

use std::rc::Rc;
use wings_ui::scale::px;

use gpui::accesskit::Role;
use gpui::{
    App, Div, Hsla, InteractiveElement, ParentElement, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Svg, Window, div, prelude::FluentBuilder, relative,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_protocol::chat_items::{ArtifactKind, ChatItem, ScreenTone};
use wings_tokens::generated::{font_size, letter_spacing_px, line_height_px, radius, spacing};
use wings_ui::Theme;
use wings_ui::controls::{status_dot, switch};
use wings_ui::icon::icon;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _, tooltip_view};

use crate::model::{
    ActionHandler, ItemFilter, OverviewAction, OverviewState, RoutineRowModel, SECTION_ITEMS,
    SECTION_ROUTINES, SECTION_SCREEN, on_click_action,
};
use crate::needs_you::{StableIdScope, scoped_element_id as row_id};
use crate::routine_row::{RoutineRow, render_retry_routines_button};
use crate::screen_thumb::{
    render_screen_preview_content, routine_inline_button, routine_inline_row, screen_preview_action,
};
use crate::view::{
    AgentStatusKind, OVERVIEW_OUTER_PX, OVERVIEW_PANEL_WIDTH_PX, classify_agent_status,
    render_agent_status_dot, screen_dot_color,
};

#[path = "display_text.rs"]
pub(crate) mod display_text;
#[path = "orb.rs"]
pub(crate) mod orb;
use display_text::center_half_away;

pub(crate) const OVERVIEW_INSET_PX: f32 = 12.0;
pub(crate) const SCREEN_PREVIEW_HEIGHT_PX: f32 =
    (OVERVIEW_PANEL_WIDTH_PX - 2.0 * (OVERVIEW_OUTER_PX + OVERVIEW_INSET_PX)) * 10.0 / 16.0;
pub(crate) const OVERVIEW_ROW_MIN_HEIGHT_PX: f32 = 36.0;
pub(crate) const SCREEN_PLACEHOLDER_ICON_PX: f32 = spacing::PORTAL_ICON_SIZE;
pub(crate) const AGENT_NAME_TRACKING_PX: f32 = letter_spacing_px::PORTAL_TRACKING_OVERVIEW;
pub(crate) const AGENT_NAME_LINE_HEIGHT_RATIO: f32 = 1.05;
pub(crate) const AGENT_STATUS_MARGIN_TOP_PX: f32 = -8.0;
pub(crate) const AGENT_STATUS_LINE_HEIGHT_RATIO: f32 = 1.3;
pub(crate) const SECTION_LABEL_LINE_HEIGHT_RATIO: f32 = 1.25;
pub(crate) const SCREEN_CAPTION_LINE_HEIGHT_RATIO: f32 = 1.35;
const SCREEN_SECTION_TITLE: &str = "Screen";
const ITEMS_EMPTY_LABEL: &str = "Files from this chat show up here";

pub(crate) fn overview_card(theme: &Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .rounded(px(radius::PORTAL_RADIUS_SETTINGS_CARD))
        .bg(theme.overview_card())
        .py(px(spacing::PORTAL_CARD_PAD_BLOCK))
        .px(px(OVERVIEW_INSET_PX))
        .overflow_hidden()
}

/// Renders the Agent identity card and, only when `state.shows_screen()` holds,
/// the nested capability-gated Screen subsection.
pub fn render_agent_section(
    state: &OverviewState,
    theme: &Theme,
    on_action: impl Fn(OverviewAction, &mut Window, &mut App) + 'static,
) -> Div {
    let handler: ActionHandler = Rc::new(on_action);
    render_agent_section_with_handler(state, theme, &handler, true)
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular())
}

pub(crate) fn render_agent_name(display_name: String, theme: &Theme) -> Div {
    // 28e866ada7:overview-pane.css:150-159, tokens/type.css:42,88,99.
    div()
        .min_w_0()
        .max_w_full()
        .overflow_hidden()
        .text_center()
        .font_family(wings_ui::faces::display())
        .text_size(px(font_size::PORTAL_TYPE_DISPLAY_XL_SIZE))
        .line_height(relative(AGENT_NAME_LINE_HEIGHT_RATIO))
        .font_weight(Theme::weight_display())
        .text_color(theme.text_primary())
        .child(display_text::render_tracked_display_text(
            display_name,
            AGENT_NAME_TRACKING_PX,
        ))
}

pub(crate) fn render_agent_status_label(status_label: String, theme: &Theme) -> Div {
    // 28e866ada7:overview-pane.css:9,161-170: 0.8125rem (13px) on line-height 1.3 (16.9px,
    // not rounded 17px, which crosses Mona Sans Medium's +0.5px baseline rounding edge).
    div()
        .min_w_0()
        .truncate()
        .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
        .line_height(relative(AGENT_STATUS_LINE_HEIGHT_RATIO))
        .font_weight(Theme::weight_regular())
        .text_color(theme.text_secondary())
        .child(status_label)
}

pub(crate) fn render_agent_status_row(
    status_indicator: Div,
    status_label: String,
    theme: &Theme,
) -> Div {
    div()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(6.0))
        .mt(px(AGENT_STATUS_MARGIN_TOP_PX))
        .min_w_0()
        .max_w_full()
        .child(status_indicator)
        .child(render_agent_status_label(status_label, theme))
}

pub(crate) fn render_agent_section_with_handler(
    state: &OverviewState,
    theme: &Theme,
    handler: &ActionHandler,
    include_screen: bool,
) -> Div {
    let display_name = if state.agent.display_name.trim().is_empty() {
        state.agent.profile.clone()
    } else {
        state.agent.display_name.clone()
    };

    let status_kind = classify_agent_status(
        &state.agent.status_label,
        state.agent.is_busy,
        !state.needs_you.is_empty(),
    );
    let status_label = match status_kind {
        AgentStatusKind::Offline => strings::SHELL_GATEWAY_MENU_OFFLINE.to_owned(),
        AgentStatusKind::NeedsYou => strings::SIDEBAR_ROW_STATUS_NEEDS_YOU.to_owned(),
        _ => state.agent.status_label.clone(),
    };
    let status_indicator = render_agent_status_dot(status_kind, theme);

    let agent_card = div()
        .id("overview-agent-card")
        .flex()
        .flex_col()
        .items_center()
        .w_full()
        .min_w_0()
        .gap(px(16.0))
        .px(px(OVERVIEW_INSET_PX))
        .debug_selector(|| "overview-agent-card".to_owned())
        .child(orb::render_agent_orb_with_override(
            &state.agent.profile,
            state.avatar_override.as_ref(),
            theme,
        ))
        .child(center_half_away(render_agent_name(display_name, theme)))
        .child(center_half_away(render_agent_status_row(
            status_indicator,
            status_label,
            theme,
        )));

    div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .gap(px(24.0))
        .debug_selector(|| "overview-agent-section".to_owned())
        .child(agent_card)
        .when_some(
            include_screen
                .then(|| render_screen_subsection(state, theme, handler))
                .flatten(),
            |el, screen| el.child(screen),
        )
}

pub(crate) fn render_screen_placeholder_icon(tone: Option<ScreenTone>, theme: &Theme) -> Svg {
    // portal-agent-screen.tsx:312-314 & overview-pane.css:403-409: `1em` (16px) quaternary
    // glyph regardless of running state (`cloud-download` -> `pixel-icons.ts:231` `download`).
    let kind = if matches!(tone, Some(ScreenTone::Missing)) {
        Icon::Updates
    } else {
        Icon::Monitor
    };
    icon(kind, SCREEN_PLACEHOLDER_ICON_PX, theme.text_quaternary())
}

pub(crate) fn render_screen_subsection(
    state: &OverviewState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Option<Div> {
    if !state.shows_screen() {
        return None;
    }

    let running = state.agent.screen_running;
    let status_caption = state.agent.effective_screen_status_label().to_owned();
    let preview_border_hover = theme.border_strong();
    let preview_action = screen_preview_action();

    let heading = div()
        .flex()
        .items_center()
        .justify_between()
        .px(px(OVERVIEW_INSET_PX))
        .py(px(4.0))
        .child(heading_link(
            "overview-screen-heading",
            SCREEN_SECTION_TITLE,
            OverviewAction::OpenScreen,
            theme,
            handler,
        ));

    let section = div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .gap(px(6.0))
        .debug_selector(|| "overview-screen-section".to_owned())
        .child(heading);
    if state.is_section_collapsed(SECTION_SCREEN) {
        return Some(section);
    }

    let preview = div()
        .id("overview-screen-preview")
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .w_full()
        .h(px(SCREEN_PREVIEW_HEIGHT_PX))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .bg(theme.field())
        .border_1()
        .border_color(theme.border_control())
        .overflow_hidden()
        .cursor_pointer()
        .hover(move |s| s.border_color(preview_border_hover))
        .debug_selector(|| "overview-screen-preview".to_owned())
        .on_click(on_click_action(handler, preview_action))
        .child(render_screen_preview_content(state, theme));

    // portal-agent-screen.tsx:287-315: the overview Screen card renders only the
    // 16:10 clickable preview and its status caption line (no trailing Start/Open button).
    let footer = div()
        .flex()
        .items_center()
        .gap(px(6.0))
        .w_full()
        .min_w_0()
        .child(status_dot(
            spacing::PORTAL_DEVICE_DOT,
            screen_dot_color(state.agent.screen_tone, running, theme),
        ))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
                .line_height(relative(SCREEN_CAPTION_LINE_HEIGHT_RATIO))
                .font_weight(Theme::weight_regular())
                .text_color(theme.text_secondary())
                .child(status_caption),
        );

    let screen_card = overview_card(theme)
        .gap(px(6.0))
        .child(preview)
        .child(footer);

    Some(section.child(screen_card))
}

/// Renders the agent-scoped Routines section with clickable `Routines ›` header,
/// connection-gated `+` button, and inline toggle switches.
pub fn render_routines_section(
    state: &OverviewState,
    theme: &Theme,
    on_action: impl Fn(OverviewAction, &mut Window, &mut App) + 'static,
) -> Div {
    let handler: ActionHandler = Rc::new(on_action);
    render_routines_section_with_handler(state, theme, &handler)
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular())
}

pub(crate) fn render_routines_section_with_handler(
    state: &OverviewState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let header = routine_line()
        .justify_between()
        .px(px(OVERVIEW_INSET_PX))
        .py(px(4.0))
        .gap(px(8.0))
        .child(heading_link(
            "overview-routines-heading",
            strings::REDESIGN_AGENT_OVERVIEW_ROUTINES,
            OverviewAction::OpenRoutines,
            theme,
            handler,
        ))
        .children(render_add_routine_button(state, theme, handler));

    let section = div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .gap(px(6.0))
        .debug_selector(|| "overview-routines-section".to_owned())
        .child(header);
    if state.is_section_collapsed(SECTION_ROUTINES) {
        return section;
    }

    let body = if state.routines_failure {
        let retry = render_retry_routines_button(theme, handler);
        routine_inline_row(strings::CRON_FAILED_LOAD, retry, theme)
    } else if state.routines.is_empty() {
        if state.shows_add_routine() {
            let add = render_new_routine_button(theme, handler);
            routine_inline_row(strings::CRON_EMPTY_TITLE_NEW, add, theme)
        } else {
            overview_card(theme).child(empty_note(strings::CRON_EMPTY_TITLE_NEW, theme).w_full())
        }
    } else {
        let (mut ids, mut box_el) = (StableIdScope::default(), overview_card(theme).px(px(0.0)));
        for r in &state.routines {
            let occ = ids.next(&r.id);
            if let Some(bound) = state.routine_handler(r, handler) {
                box_el = box_el.child(RoutineRow::new(occ, r, theme, &bound));
            } else {
                let pending = routine_switch(occ, r, theme, "overview-routine-pending")
                    .cursor(gpui::CursorStyle::OperationNotAllowed)
                    .opacity(0.5);
                box_el = box_el.child(routine_body(occ, r, theme, handler).child(pending));
            }
        }
        // A press on one machine must not complete on another machine's same-id row.
        return section.child(box_el.id(state.routine_card_id()));
    };

    section.child(body)
}

pub(crate) fn render_add_routine_button(
    state: &OverviewState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Option<Stateful<Div>> {
    if !state.shows_add_routine() {
        return None;
    }
    let rest_fg = theme.text_quaternary();
    let (hover_bg, hover_fg) = (theme.row_hover(), theme.text_primary());
    let tip_theme = *theme;
    Some(
        routine_line()
            .id("overview-routines-add")
            .group("overview-routines-add")
            .flex_none()
            .justify_center()
            .size(px(spacing::PORTAL_TARGET_MIN))
            .rounded(px(radius::PORTAL_RADIUS_CONTROL))
            .bg(theme.transparent())
            .text_color(rest_fg)
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .debug_selector(|| "overview-routines-add".to_owned())
            .timed_tooltip(TipKind::Default, move |_, cx| {
                tooltip_view(strings::CRON_NEW_CRON, tip_theme, cx)
            })
            .on_click(on_click_action(handler, OverviewAction::AddRoutine))
            .child(
                icon(Icon::Plus, 14.0, rest_fg)
                    .group_hover("overview-routines-add", move |s| s.text_color(hover_fg)),
            ),
    )
}

pub(crate) fn render_new_routine_button(theme: &Theme, handler: &ActionHandler) -> Stateful<Div> {
    let act = OverviewAction::AddRoutine;
    let label = strings::CRON_NEW_CRON;
    routine_inline_button("overview-routines-new", label, true, act, theme, handler)
}

fn routine_line() -> Div {
    div().flex().items_center()
}

pub(crate) fn render_routine_select(
    occ: usize,
    routine: &RoutineRowModel,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let act = OverviewAction::SelectRoutine(routine.id.clone());
    let (ico, fg) = (spacing::PORTAL_ICON_SIZE, theme.text_tertiary());
    let ring = theme.focus_ring();
    routine_line()
        .id(row_id("overview-routine-select", &routine.id, occ))
        .flex_1()
        .min_w_0()
        .flex_shrink(1.0)
        .min_h(px(OVERVIEW_ROW_MIN_HEIGHT_PX))
        .gap(px(10.0))
        .cursor_pointer()
        .role(Role::Button)
        .aria_label(routine.name.clone())
        .tab_index(0)
        .border_1()
        .border_color(theme.transparent())
        .focus_visible(move |s| s.border_color(ring))
        .on_click(on_click_action(handler, act))
        .child(icon(Icon::Clock, ico, fg))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(font_size::PORTAL_TYPE_BODY_SIZE))
                .line_height(px(19.0))
                .font_weight(Theme::weight_medium())
                .text_color(theme.text_primary())
                .child(wings_ui::one_line(routine.name.clone())),
        )
}

pub(crate) fn render_routine_row(
    occ: usize,
    routine: &RoutineRowModel,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    routine_body(occ, routine, theme, handler)
        .child(render_routine_toggle(occ, routine, theme, handler))
}

fn routine_body(occ: usize, row: &RoutineRowModel, t: &Theme, h: &ActionHandler) -> Stateful<Div> {
    let hover = t.row_hover();
    routine_line()
        .id(row_id("overview-routine-row", &row.id, occ))
        .debug_selector(|| "overview-routine-row".to_owned())
        .hover(move |s| s.bg(hover))
        .gap(px(10.0))
        .w_full()
        .min_w_0()
        .min_h(px(OVERVIEW_ROW_MIN_HEIGHT_PX))
        .px(px(OVERVIEW_INSET_PX))
        .child(render_routine_select(occ, row, t, h))
}

pub(crate) fn render_routine_toggle(
    occ: usize,
    routine: &RoutineRowModel,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let hover = theme.row_hover();
    let act = OverviewAction::ToggleRoutine(routine.id.clone());
    let ring = theme.focus_ring();
    routine_switch(occ, routine, theme, "overview-routine-toggle")
        .cursor_pointer()
        .tab_index(0)
        .focus_visible(move |s| s.border_color(ring))
        .hover(move |s| s.bg(hover))
        .on_click(on_click_action(handler, act))
}

fn routine_switch(occ: usize, row: &RoutineRowModel, theme: &Theme, prefix: &str) -> Stateful<Div> {
    let verb = if row.enabled { "Disable" } else { "Enable" };
    routine_line()
        .id(row_id(prefix, &row.id, occ))
        .debug_selector(|| "overview-routine-toggle".to_owned())
        .flex_none()
        .rounded_full()
        .role(Role::Switch)
        .aria_label(format!("{verb} {}", row.name))
        .aria_toggled(row.enabled.into())
        .border_1()
        .border_color(theme.transparent())
        .m(px(-1.0))
        .child(switch(row.enabled, theme))
}

/// Renders the chat-scoped Items section with count badge, kind-gated filter
/// pills, and a stacked list of matching item rows.
pub fn render_items_section(
    state: &OverviewState,
    theme: &Theme,
    on_action: impl Fn(OverviewAction, &mut Window, &mut App) + 'static,
) -> Div {
    let handler: ActionHandler = Rc::new(on_action);
    render_items_section_with_handler(state, theme, &handler)
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular())
}

pub(crate) fn render_items_section_with_handler(
    state: &OverviewState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let total = state.items.total();
    let header = div()
        .flex()
        .items_center()
        .px(px(OVERVIEW_INSET_PX))
        .py(px(4.0))
        .gap(px(6.0))
        .child(
            div()
                .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
                .line_height(relative(SECTION_LABEL_LINE_HEIGHT_RATIO))
                .font_weight(Theme::weight_regular())
                .text_color(theme.text_quaternary())
                .child(strings::REDESIGN_CHAT_ITEMS_PANE),
        )
        .when(total > 0, |el| {
            el.child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded_full()
                    .bg(theme.brand_card())
                    .text_color(theme.text_brand())
                    .font_family(wings_ui::faces::signal())
                    .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
                    .line_height(px(15.0))
                    .font_weight(Theme::weight_display())
                    .child(SharedString::from(total.to_string())),
            )
        });

    let section = div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .gap(px(6.0))
        .debug_selector(|| "overview-items-section".to_owned())
        .child(header);
    if state.is_section_collapsed(SECTION_ITEMS) {
        return section;
    }

    let visible = state.filtered_items();
    let body = if visible.is_empty() {
        overview_card(theme).child(empty_note(ITEMS_EMPTY_LABEL, theme).w_full())
    } else {
        let (mut ids, mut box_el) = (StableIdScope::default(), overview_card(theme).px(px(0.0)));
        for it in &visible {
            box_el = box_el.child(render_item_row(ids.next(&it.id), it, theme, handler));
        }
        box_el
    };

    section
        .when_some(render_item_filters(state, theme, handler), |el, filters| {
            el.child(filters)
        })
        .child(body)
}

pub(crate) fn render_item_filters(
    state: &OverviewState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Option<Div> {
    if !state.shows_item_filters() {
        return None;
    }
    let active = state.effective_item_filter();
    Some(
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .px(px(OVERVIEW_INSET_PX))
            .gap(px(4.0))
            .debug_selector(|| "overview-item-filters".to_owned())
            .child(filter_pill(
                "overview-filter-all",
                strings::REDESIGN_CHAT_ITEMS_TABS_ALL,
                None,
                active == ItemFilter::All,
                ItemFilter::All,
                theme,
                handler,
            ))
            .child(filter_pill(
                "overview-filter-files",
                strings::REDESIGN_CHAT_ITEMS_TABS_FILES,
                Some(state.items.file_count),
                active == ItemFilter::Files,
                ItemFilter::Files,
                theme,
                handler,
            ))
            .child(filter_pill(
                "overview-filter-links",
                strings::REDESIGN_CHAT_ITEMS_TABS_WEB,
                Some(state.items.web_count),
                active == ItemFilter::Links,
                ItemFilter::Links,
                theme,
                handler,
            )),
    )
}

pub(crate) fn filter_pill_hover_colors(selected: bool, theme: &Theme) -> (Hsla, Hsla) {
    // overview-pane.css:462-470: `[aria-pressed='true']` follows `:hover` at equal specificity,
    // so the selected chip keeps its translucent `brand_selected` fill and `text_brand` ink.
    if selected {
        (theme.brand_selected(), theme.text_brand())
    } else {
        (theme.row_hover(), theme.text_primary())
    }
}

pub(crate) const fn item_kind_icon(kind: ArtifactKind) -> Icon {
    match kind {
        ArtifactKind::Link => Icon::Globe,
        ArtifactKind::Image => Icon::Image,
        // overview-pane.tsx:508 uses PixelIcon `file` (`Icon::Files` in `gen_design.py:136`).
        ArtifactKind::File => Icon::Files,
    }
}

fn filter_pill(
    id: &'static str,
    label: impl Into<SharedString>,
    count: Option<usize>,
    selected: bool,
    filter: ItemFilter,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let (bg, fg) = if selected {
        (theme.brand_selected(), theme.text_brand())
    } else {
        (theme.control(), theme.text_secondary())
    };
    let (hover_bg, hover_fg) = filter_pill_hover_colors(selected, theme);

    div()
        .id(id)
        .flex_none()
        .flex()
        .items_center()
        .gap(px(4.0))
        .px(px(8.0))
        .py(px(2.0))
        .rounded(px(radius::PORTAL_RADIUS_ROUND))
        .bg(bg)
        .border_1()
        .border_color(theme.transparent())
        .text_color(fg)
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE))
        .font_weight(Theme::weight_medium())
        .whitespace_nowrap()
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
        .on_click(on_click_action(
            handler,
            OverviewAction::SetItemFilter(filter),
        ))
        .child(label.into())
        .when_some(count, |el, n| {
            el.child(
                div()
                    .font_family(wings_ui::faces::signal())
                    .opacity(0.75)
                    .child(SharedString::from(n.to_string())),
            )
        })
}

pub(crate) fn render_item_row(
    occ: usize,
    item: &ChatItem,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let row_hover = theme.row_hover();
    let kind_icon = item_kind_icon(item.kind);
    let badge = item.badge.trim().to_ascii_uppercase();
    let act = OverviewAction::OpenItem(item.id.clone());
    let (ico, fg) = (spacing::PORTAL_ICON_SIZE, theme.text_tertiary());

    div()
        .id(row_id("overview-item-row", &item.id, occ))
        .flex()
        .items_center()
        .gap(px(10.0))
        .w_full()
        .min_w_0()
        .min_h(px(OVERVIEW_ROW_MIN_HEIGHT_PX))
        .px(px(OVERVIEW_INSET_PX))
        .cursor_pointer()
        .hover(move |s| s.bg(row_hover))
        .on_click(on_click_action(handler, act))
        .child(icon(kind_icon, ico, fg))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex_shrink(1.0)
                .truncate()
                .text_size(px(font_size::PORTAL_TYPE_BODY_SIZE))
                .line_height(px(19.0))
                .font_weight(Theme::weight_medium())
                .text_color(theme.text_primary())
                .child(wings_ui::one_line(item.label.clone())),
        )
        .when(!badge.is_empty(), |el| {
            el.child(
                div()
                    .ml_auto()
                    .flex_none()
                    .font_family(wings_ui::faces::signal())
                    .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
                    .line_height(px(12.0))
                    .font_weight(Theme::weight_display())
                    .text_color(theme.text_tertiary())
                    .whitespace_nowrap()
                    .child(SharedString::from(badge)),
            )
        })
}

pub(crate) fn empty_note(label: &'static str, theme: &Theme) -> Div {
    div()
        .flex()
        .items_center()
        .min_w_0()
        .min_h(px(OVERVIEW_ROW_MIN_HEIGHT_PX))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(px(font_size::PORTAL_TYPE_BODY_SIZE))
                .line_height(px(19.0))
                .font_weight(Theme::weight_medium())
                .text_color(theme.text_quaternary())
                .child(label),
        )
}

pub(crate) fn heading_link(
    id: &'static str,
    label: &'static str,
    action: OverviewAction,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(px(6.0))
        .cursor_pointer()
        .hover(|s| s.underline())
        .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
        .line_height(relative(SECTION_LABEL_LINE_HEIGHT_RATIO))
        .font_weight(Theme::weight_regular())
        .text_color(theme.text_brand())
        .on_click(on_click_action(handler, action))
        .child(label)
        .child(icon(Icon::ChevronRight, 12.0, theme.text_brand()))
}
