//! The `+N` button's list of all tabs, with a search field (`portal-tab-overflow.tsx`).

use gpui::{
    AnyElement, Div, InteractiveElement, IntoElement, MouseButton, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_i18n::tabs::search_tabs;
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::{dot, icon};
use wings_ui::menu::menu_surface;
use wings_ui::scale::px;

use crate::model::{ShellAction, ShellActionHandler, ShellState, TAB_COMMAND_PREFIX, TabItem};
use crate::overlays::stop_mouse_down;

const MIN_WIDTH: f32 = 240.0;
const MAX_WIDTH: f32 = 320.0;
const PAD: f32 = 4.0;
const GAP: f32 = 6.0;
const CLOSE_GROUP: &str = "portal-tab-list-close";
const LIST_MAX_HEIGHT: f32 = 288.0;
const ROW_HEIGHT: f32 = 36.0;
const DOT: f32 = 6.0;

/// What is typed into the open list, and the row the arrow keys are on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TabList {
    pub query: String,
    pub at: usize,
    /// The pointer lit that row, so it shows its close button.
    pub pointed: bool,
}

/// What a key did to the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TabListKey {
    Changed,
    Pick(String),
    Close,
    Ignored,
}

impl ShellState {
    /// The tabs the list shows: those whose name holds the typed text.
    pub fn listed_tabs(&self) -> Vec<&TabItem> {
        let list = self.tab_list.as_ref();
        let query = list.map_or_else(String::new, |l| l.query.trim().to_lowercase());
        let mut tabs = self.visual_tabs();
        tabs.retain(|t| t.title.to_lowercase().contains(&query));
        tabs
    }

    /// Handles a key while the list is open.
    pub fn tab_list_key(&mut self, key: &str, text: Option<&str>) -> TabListKey {
        let shown = self.listed_tabs();
        let count = shown.len();
        let Some(list) = self.tab_list.as_ref() else {
            return TabListKey::Ignored;
        };
        let at = list.at.min(count.saturating_sub(1));
        let picked = shown.get(at).map(|t| t.id.clone());
        let Some(list) = self.tab_list.as_mut() else {
            return TabListKey::Ignored;
        };
        match key {
            "escape" => return TabListKey::Close,
            "enter" => return picked.map_or(TabListKey::Changed, TabListKey::Pick),
            "down" if count > 0 => (list.at, list.pointed) = ((at + 1) % count, false),
            "up" if count > 0 => (list.at, list.pointed) = ((at + count - 1) % count, false),
            "home" if count > 0 => (list.at, list.pointed) = (0, false),
            "end" if count > 0 => (list.at, list.pointed) = (count - 1, false),
            "down" | "up" | "home" | "end" => {}
            "backspace" => {
                list.query.pop();
            }
            _ => match text.filter(|t| !t.is_empty() && !t.chars().any(char::is_control)) {
                Some(text) => list.query.push_str(text),
                None => return TabListKey::Ignored,
            },
        }
        TabListKey::Changed
    }
}

fn search_field(
    state: &ShellState,
    list: &TabList,
    input: Option<AnyElement>,
    theme: &Theme,
) -> Div {
    let body = if let Some(el) = input {
        div()
            .min_w_0()
            .flex_1()
            .flex()
            .items_center()
            .overflow_hidden()
            .child(el)
    } else {
        let empty = list.query.is_empty();
        let (text, ink) = if empty {
            (search_tabs(state.tabs.len()), theme.text_tertiary())
        } else {
            (list.query.clone(), theme.text_primary())
        };
        let caret = (!wings_ui::capture_hide_caret()).then(|| {
            div()
                .flex_none()
                .w(px(1.5))
                .h(px(16.0))
                .bg(theme.focus_ring())
        });
        let (before, after) = if empty { (caret, None) } else { (None, caret) };
        div()
            .min_w_0()
            .flex_1()
            .flex()
            .items_center()
            .overflow_hidden()
            .children(before)
            .child(div().min_w_0().truncate().text_color(ink).child(text))
            .children(after)
    };
    div()
        .debug_selector(|| "portal-tab-list-search".to_owned())
        .mb(px(GAP))
        .px(px(8.0))
        .py(px(GAP))
        .flex()
        .items_center()
        .gap(px(GAP))
        .border_1()
        .border_color(theme.border_control())
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .cursor_text()
        .child(icon(Icon::Search, 12.0, theme.text_tertiary()))
        .child(body)
}

fn row(
    at: usize,
    tab: &TabItem,
    lit: bool,
    pointed: bool,
    can_close: bool,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> impl IntoElement + use<> {
    let key = SharedString::from(format!("portal-tab-list-{}", tab.id));
    let selector = key.clone();
    let (id, pick, hover) = (tab.id.clone(), on_action.clone(), on_action.clone());
    let mark = if tab.active {
        theme.text_brand()
    } else {
        theme.transparent()
    };
    let close = (can_close && lit && pointed).then(|| {
        let (id, act) = (tab.id.clone(), on_action.clone());
        let key = SharedString::from(format!("portal-tab-list-close-{}", tab.id));
        let (selector, over) = (key.clone(), theme.text_primary());
        div()
            .id(key)
            .debug_selector(move || selector.to_string())
            .group(CLOSE_GROUP)
            .size(px(spacing::PORTAL_TARGET_MIN))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(radius::PORTAL_RADIUS_CONTROL))
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                act(ShellAction::CloseTab(id.clone()), window, cx);
            })
            .child(
                icon(Icon::Close, 11.0, theme.text_secondary())
                    .group_hover(CLOSE_GROUP, move |s| s.text_color(over)),
            )
    });
    let actions = div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(4.0))
        .when(!lit, |el| el.invisible())
        .child(
            div()
                .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
                .text_color(theme.text_tertiary())
                .child("↵"),
        )
        .children(close);
    div()
        .id(key)
        .debug_selector(move || selector.to_string())
        .min_h(px(ROW_HEIGHT))
        .px(px(8.0))
        .flex()
        .items_center()
        .gap(px(8.0))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .text_color(theme.text_primary())
        .cursor_pointer()
        .when(lit, |el| el.bg(theme.floating_hover()))
        .on_hover(move |over, window, cx| {
            if *over && !(lit && pointed) {
                hover(ShellAction::PointAtTab(at), window, cx);
            }
        })
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            pick(ShellAction::ToggleTabList, window, cx);
            pick(ShellAction::SelectTab(id.clone()), window, cx);
        })
        .child(div().flex_none().child(dot(DOT, mark)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .when(tab.active, |el| el.font_weight(Theme::weight_semibold()))
                .child(wings_ui::one_line(tab.title.clone())),
        )
        .child(actions)
}

pub(crate) fn surface(
    state: &ShellState,
    list: &TabList,
    input: Option<AnyElement>,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Div {
    let shown = state.listed_tabs();
    let at = list.at.min(shown.len().saturating_sub(1));
    let mut rows = div().w_full().flex().flex_col();
    for (n, tab) in shown.into_iter().enumerate() {
        let can_close = tab.closeable && !state.is_tab_pinned(tab);
        rows = rows.child(row(
            n,
            tab,
            n == at,
            list.pointed,
            can_close,
            theme,
            on_action,
        ));
    }
    let scroll = div()
        .id("portal-tab-list")
        .debug_selector(|| "portal-tab-list".to_owned())
        .w_full()
        .max_h(px(LIST_MAX_HEIGHT))
        .overflow_y_scroll()
        .child(rows);
    let (act, over, ink) = (
        on_action.clone(),
        theme.floating_hover(),
        theme.text_primary(),
    );
    let close_all = div()
        .id("portal-tab-list-close-all")
        .debug_selector(|| "portal-tab-list-close-all".to_owned())
        .w_full()
        .min_h(px(ROW_HEIGHT))
        .pl(px(22.0))
        .pr(px(8.0))
        .flex()
        .items_center()
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .text_color(theme.text_secondary())
        .cursor_pointer()
        .hover(move |s| s.bg(over).text_color(ink))
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            act(ShellAction::ToggleTabList, window, cx);
            let all = format!("{TAB_COMMAND_PREFIX}close-all:");
            act(ShellAction::RunCommand(all), window, cx);
        })
        .child(strings::ZONES_CLOSE_ALL);
    menu_surface(theme)
        .debug_selector(|| "portal-tab-list-menu".to_owned())
        .min_w(px(MIN_WIDTH))
        .max_w(px(MAX_WIDTH))
        .p(px(PAD))
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular())
        .text_size(px(font_size::PORTAL_TYPE_UI_SIZE))
        .on_any_mouse_down(stop_mouse_down)
        .child(search_field(state, list, input, theme))
        .child(scroll)
        .child(
            div()
                .h(px(1.0))
                .my(px(GAP))
                .mx(px(8.0))
                .bg(theme.border_divider()),
        )
        .child(close_all)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_filters_and_the_arrows_wrap() {
        let mut state = ShellState::default();
        for name in ["Release notes", "Fix login", "Release plan"] {
            state.open_tab(TabItem::new(name, name));
        }
        assert_eq!(state.tab_list_key("down", None), TabListKey::Ignored);
        state.apply_action(&ShellAction::ToggleTabList);
        assert!(state.tab_menu_open);
        for (key, at) in [("down", 1), ("down", 2), ("down", 0), ("up", 2)] {
            assert_eq!(state.tab_list_key(key, None), TabListKey::Changed);
            assert_eq!(state.tab_list.as_ref().map(|l| l.at), Some(at));
        }
        for text in ["R", "E", "l", "e", " "] {
            state.tab_list_key(text, Some(text));
        }
        let names: Vec<&str> = state
            .listed_tabs()
            .iter()
            .map(|t| t.title.as_str())
            .collect();
        assert_eq!(names, ["Release notes", "Release plan"]);
        // The row stays inside the shorter list.
        let pick = state.tab_list_key("enter", None);
        assert_eq!(pick, TabListKey::Pick("Release plan".into()));
        state.tab_list_key("z", Some("z"));
        assert!(state.listed_tabs().is_empty());
        assert_eq!(state.tab_list_key("enter", None), TabListKey::Changed);
        assert_eq!(state.tab_list_key("escape", None), TabListKey::Close);

        // Opened again it starts empty, and the View menu is not the list.
        state.apply_action(&ShellAction::ToggleTabList);
        assert!(!state.tab_menu_open && state.tab_list.is_none());
        state.apply_action(&ShellAction::ToggleTabList);
        assert_eq!(state.tab_list, Some(TabList::default()));
        state.apply_action(&ShellAction::ToggleTabMenu);
        state.apply_action(&ShellAction::ToggleTabMenu);
        assert!(state.tab_menu_open && state.tab_list.is_none());
    }
}
