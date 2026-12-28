//! Sidebar search input row, supporting either an injected `ComposerInput` element from
//! `wings-app` or the static fallback label for standalone `wings-sidebar` tests.

use std::rc::Rc;

use gpui::{
    AnyElement, Div, InteractiveElement, MouseButton, ParentElement, SharedString, Stateful,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{colors, font_size, line_height_px, radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::{icon, spinner};
use wings_ui::scale::px;

use crate::model::{SidebarAction, SidebarActionHandler, SidebarState, on_click_action};

const CLEAR_BTN_PX: f32 = 24.0;
const CLEAR_ICON_PX: f32 = 14.0;
const CLEAR_RADIUS_PX: f32 = 4.0;
const SPINNER_PX: f32 = 14.0;
const SPINNER_ALPHA: f32 = 0.7;
const CLEAR_ALPHA: f32 = 0.85;

pub(crate) fn render_search_row(
    state: &SidebarState,
    filter_menu: Option<AnyElement>,
    search_input: Option<AnyElement>,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    let (has_query, focused) = (!state.search_query.is_empty(), state.search_focused);
    let pending = state.chat_list.search.pending;
    let hover = theme.sidebar_hover();
    let (hover_bg, rest_bg, icon_color) = if focused {
        (hover, hover, theme.text_secondary())
    } else {
        (
            theme.token_color("portal-raw-ink-2", colors::PORTAL_RAW_INK_2),
            theme.transparent(),
            theme.sidebar_label(),
        )
    };
    // Desktop draws its 2 px focus ring with `box-shadow: inset 0 0 0 2px`, so the inner
    // padding never shifts horizontally when focused (`1 + 12 == 2 + 11 == 13 px`).
    let pad_x = if focused {
        spacing::PORTAL_SIDEBAR_ACTION_PAD - 1.0
    } else {
        spacing::PORTAL_SIDEBAR_ACTION_PAD
    };
    let caret = || {
        div()
            .flex_none()
            .w(px(1.5))
            .h(px(16.0))
            .bg(theme.text_primary())
            .debug_selector(|| "sidebar-search-caret".to_owned())
    };
    let blur_handler = Rc::clone(handler);
    let field = if let Some(input) = search_input {
        div()
            .min_w_0()
            .flex_1()
            .flex()
            .items_center()
            .overflow_hidden()
            .text_size(px(font_size::PORTAL_TYPE_UI_SIZE))
            .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
            .font_weight(Theme::weight_regular())
            .text_color(theme.text_primary())
            .child(div().w_full().min_w_0().child(input))
    } else {
        div()
            .min_w_0()
            .flex_1()
            .flex()
            .items_center()
            .overflow_hidden()
            .when(focused && !has_query, |el| el.child(caret()))
            .child(render_search_row_label(
                &state.search_query,
                has_query,
                theme,
            ))
            .when(focused && has_query, |el| el.child(caret()))
    };
    let clear_hover = theme.control_hover();
    let clear_active = theme.control_pressed();

    div()
        .id("sidebar-search")
        .flex_none()
        .flex()
        .items_center()
        .gap(px(spacing::PORTAL_SIDEBAR_ACTION_GAP))
        .min_w_0()
        .h(px(crate::density::panel_height(theme)))
        .px(px(pad_x))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .bg(rest_bg)
        .when(focused, |el| el.border_2().border_color(theme.focus_ring()))
        .when(!focused, |el| {
            el.border_1().border_color(theme.sidebar_action_rim())
        })
        .cursor_text()
        .hover(move |s| s.bg(hover_bg))
        .debug_selector(|| "sidebar-search".to_owned())
        .on_click(on_click_action(handler, SidebarAction::FocusSearch))
        .when(focused, |el| {
            el.on_mouse_down_out(move |event, window, cx| {
                // Only primary clicks outside the search box blur it; right-clicking
                // elsewhere (e.g. a transcript context menu) matches Desktop and the
                // composer by keeping focus return pointing at the search field.
                if event.button == MouseButton::Left {
                    blur_handler(SidebarAction::BlurSearch, window, cx);
                }
            })
        })
        .child(icon(Icon::Search, spacing::PORTAL_ICON_SIZE, icon_color))
        .child(field)
        .when_some(filter_menu, ParentElement::child)
        .when(pending, |el| {
            el.child(spinner(
                SPINNER_PX,
                theme.text_muted().opacity(SPINNER_ALPHA),
            ))
        })
        .when(!pending && has_query, |el| {
            let clear_handler = Rc::clone(handler);
            let clear_action = search_clear_action(&state.search_query);
            el.child(
                div()
                    .id("sidebar-search-clear")
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(CLEAR_BTN_PX))
                    .rounded(px(CLEAR_RADIUS_PX))
                    .bg(theme.transparent())
                    .cursor_pointer()
                    .hover(move |s| s.bg(clear_hover))
                    .active(move |s| s.bg(clear_active))
                    .debug_selector(|| "sidebar-search-clear".to_owned())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        clear_handler(clear_action.clone(), window, cx);
                    })
                    .child(icon(
                        Icon::Close,
                        CLEAR_ICON_PX,
                        theme.text_muted().opacity(CLEAR_ALPHA),
                    )),
            )
        })
}

pub(crate) fn render_search_row_label(query: &str, has_query: bool, theme: &Theme) -> Div {
    div()
        .min_w_0()
        .truncate()
        .text_size(px(font_size::PORTAL_TYPE_UI_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
        .font_weight(Theme::weight_regular())
        .text_color(if has_query {
            theme.text_primary()
        } else {
            theme.sidebar_label()
        })
        .child(if has_query {
            SharedString::from(query.to_owned())
        } else {
            SharedString::new_static(strings::SIDEBAR_SEARCH_PLACEHOLDER)
        })
}

pub(crate) fn search_clear_action(query: &str) -> SidebarAction {
    if query.is_empty() {
        SidebarAction::ToggleSearch
    } else {
        SidebarAction::SetSearch(String::new())
    }
}

#[cfg(test)]
mod tests {
    use gpui::Styled;
    use wings_tokens::generated::spacing;
    use wings_ui::Theme;
    use wings_ui::scale::px;

    use super::*;
    use crate::model::action_handler;

    #[test]
    fn focus_ring_keeps_horizontal_inset_and_rest_border_matches_rim() {
        let handler = action_handler(|_, _, _| {});
        for theme in [Theme::dark(), Theme::light()] {
            let mut state = SidebarState {
                search_open: true,
                search_focused: false,
                ..SidebarState::default()
            };
            let mut rest_empty = render_search_row(&state, None, None, &theme, &handler);
            assert_eq!(rest_empty.style().border_widths.top, Some(px(1.0).into()));
            assert_eq!(
                rest_empty.style().padding.left,
                Some(px(spacing::PORTAL_SIDEBAR_ACTION_PAD).into())
            );
            assert_eq!(
                rest_empty.style().border_color,
                Some(theme.sidebar_action_rim())
            );
            assert_eq!(
                rest_empty.style().size.height,
                Some(px(spacing::PORTAL_ROW_PANEL).into())
            );

            state.search_query = "agent mark".into();
            let mut rest_query = render_search_row(&state, None, None, &theme, &handler);
            assert_eq!(
                rest_query.style().border_color,
                Some(theme.sidebar_action_rim())
            );

            state.search_focused = true;
            let mut focused = render_search_row(&state, None, None, &theme, &handler);
            assert_eq!(focused.style().border_widths.top, Some(px(2.0).into()));
            assert_eq!(
                focused.style().padding.left,
                Some(px(spacing::PORTAL_SIDEBAR_ACTION_PAD - 1.0).into())
            );
            assert_eq!(focused.style().border_color, Some(theme.focus_ring()));
        }
    }
}
