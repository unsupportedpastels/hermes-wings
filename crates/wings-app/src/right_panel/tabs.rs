//! The panel's tab row and its "add a tool" menu.

use std::rc::Rc;

use gpui::{
    Anchor, AnyElement, Div, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder,
};
use wings_i18n::generated::strings as s;
use wings_icons::generated::Icon;
use wings_overview::model::{ActionHandler as OverviewHandler, OverviewAction};
use wings_overview::more_menu::{
    PANEL_TOOL_BUTTON_PX, add_tool_anchor, render_more_menu, track_add_tool_trigger,
};
use wings_shell::model::ShellAction;
use wings_tokens::generated::{font_size as fs, line_height_px as lh, radius, spacing};
use wings_ui::Theme;
use wings_ui::controls::icon_button;
use wings_ui::icon::icon;
use wings_ui::menu::{deferred_anchored_menu, menu_heading, menu_row, menu_surface};
use wings_ui::scale::px;
use wings_ui::z_order::POPOVER;

use super::{Cx, Tool, Ws, artifacts, close, open, show_browser, show_overview, state};
use crate::workspace_actions::browser_pane::{RightPaneMode, close_pane};

const TAB_HEIGHT_PX: f32 = 32.0;
const TAB_ICON_PX: f32 = 13.0;
const TAB_CLOSE_PX: f32 = 16.0;
const TAB_LABEL_MAX_PX: f32 = 160.0;

impl Tool {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Files => s::SIDEBAR_FILES,
            Self::Terminal => s::RIGHT_SIDEBAR_TERMINAL,
            Self::Review => s::STATUS_STACK_CODING_REVIEW,
            Self::Artifact => s::ARTIFACT_CARD_KIND_HTML,
        }
    }
    const fn icon(self) -> Icon {
        match self {
            Self::Files => Icon::Files,
            Self::Terminal => Icon::Terminal,
            Self::Review => Icon::ArrowsHorizontal,
            Self::Artifact => Icon::FileText,
        }
    }
}

/// One entry of the row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tab {
    Overview,
    Tool(Tool),
    /// The artifact at this place among the open ones.
    Artifact(usize),
    Browser,
    Screen,
}

impl Tab {
    const fn view(self) -> (&'static str, &'static str, Icon) {
        match self {
            Self::Overview => (
                "tool-tab-overview",
                s::REDESIGN_AGENT_SETTINGS_OVERVIEW,
                wings_overview::view::OVERVIEW_TAB_ICON,
            ),
            Self::Tool(tool) => (tool.key(), tool.label(), tool.icon()),
            Self::Artifact(_) => Self::Tool(Tool::Artifact).view(),
            Self::Browser => (
                "tool-tab-browser",
                s::ASSISTANT_TOOL_PREFIXES_BROWSER,
                Icon::Globe,
            ),
            Self::Screen => ("tool-tab-screen", s::BOTS_SCREEN_TITLE, Icon::Monitor),
        }
    }
}

/// The open tabs, and the one in front.
pub(super) fn tabs(ws: &Ws) -> (Vec<Tab>, Tab) {
    let panel = &ws.browser_pane.tools;
    let mut out = vec![Tab::Overview];
    for tool in panel.tabs() {
        match tool {
            Tool::Artifact => out.extend((0..panel.artifacts.titles().count()).map(Tab::Artifact)),
            tool => out.push(Tab::Tool(*tool)),
        }
    }
    let web = match ws.browser_pane.mode {
        RightPaneMode::Browser => Some(Tab::Browser),
        RightPaneMode::BotScreen => Some(Tab::Screen),
        RightPaneMode::Closed => None,
    };
    out.extend(web);
    let front = panel.front().map(|tool| match tool {
        Tool::Artifact => Tab::Artifact(panel.artifacts.front()),
        tool => Tab::Tool(tool),
    });
    let front = front.or(web);
    (out, front.unwrap_or(Tab::Overview))
}

/// Scrolls the row so the front tab is in view.
pub(super) fn scroll_to_front(ws: &Ws) {
    let (all, front) = tabs(ws);
    if let Some(at) = all.iter().position(|t| *t == front) {
        ws.browser_pane.tools.strip.scroll_to_item(at);
    }
}

pub(super) fn select(ws: &mut Ws, tab: Tab, window: &mut Window, cx: &mut Cx<'_>) {
    match tab {
        Tab::Overview => show_overview(ws, cx),
        Tab::Tool(tool) => open(ws, tool, window, cx),
        Tab::Artifact(at) => {
            state(ws).artifacts.select(at);
            open(ws, Tool::Artifact, window, cx);
        }
        Tab::Browser | Tab::Screen => show_browser(ws, cx),
    }
}

/// Closes `tab`. A tool that really closed can be reopened.
pub(super) fn close_tab(ws: &mut Ws, tab: Tab, window: &mut Window, cx: &mut Cx<'_>) {
    match tab {
        Tab::Overview => {}
        Tab::Tool(tool) => {
            close(ws, tool, window, cx);
            if !state(ws).tabs().contains(&tool) {
                ws.shell.record_closed_pane(tool.key());
            }
        }
        Tab::Artifact(at) => artifacts::close(ws, at, window, cx),
        Tab::Browser | Tab::Screen => close_pane(ws, cx),
    }
}

fn render_tab(ws: &Ws, tab: Tab, active: bool, theme: &Theme, cx: &Cx<'_>) -> AnyElement {
    let (id, label, glyph) = tab.view();
    let (mut id, mut label) = (id.to_owned(), SharedString::new_static(label));
    if let Tab::Artifact(at) = tab {
        id = format!("{id}-{at}");
        let title = ws.browser_pane.tools.artifacts.titles().nth(at);
        label = title.map_or(label, |title| title.to_owned().into());
    }
    let unsaved = tab == Tab::Tool(Tool::Files) && super::files::edit::is_dirty(ws);
    let ink = if active {
        theme.nav_ink_active()
    } else {
        theme.nav_ink()
    };
    let (hover, weak, weak_close) = (theme.nav_fill_hover(), cx.weak_entity(), cx.weak_entity());
    let selector = SharedString::from(format!("tool-tab-{}", id.trim_start_matches("tool-tab-")));
    let close_id = SharedString::from(format!("{selector}-close"));
    let (sel, close_sel) = (selector.to_string(), close_id.to_string());
    let viewer = (tab == Tab::Screen).then(|| ws.browser_pane.bot_screen.viewer_generation());
    let close_button = (tab != Tab::Overview).then(|| {
        icon_button(close_id, Icon::Close, 10.0, TAB_CLOSE_PX, theme)
            .debug_selector(move || close_sel.clone())
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                let _ = weak_close.update(cx, |ws, cx| {
                    if viewer.is_none_or(|generation| {
                        ws.browser_pane.bot_screen.viewer_generation() == generation
                    }) {
                        close_tab(ws, tab, window, cx);
                    }
                });
            })
    });
    div()
        // Scope the whole tab so a stale Close press cannot bubble into selecting it either.
        .id(match viewer {
            Some(generation) => gpui::ElementId::NamedInteger(selector, generation),
            None => selector.into(),
        })
        .debug_selector(move || sel.clone())
        .flex_none()
        .flex()
        .items_center()
        .gap(px(4.0))
        .h(px(TAB_HEIGHT_PX))
        .px(px(12.0))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .text_size(px(fs::PORTAL_TYPE_UI_SIZE))
        .line_height(px(lh::PORTAL_SIDEBAR_ROW_LINE))
        .font_weight(Theme::weight_medium())
        .text_color(ink)
        .whitespace_nowrap()
        .cursor_pointer()
        .when(active, |el| el.bg(theme.nav_fill_selected()))
        .when(!active, |el| el.hover(move |st| st.bg(hover)))
        .child(icon(glyph, TAB_ICON_PX, ink))
        .child(div().max_w(px(TAB_LABEL_MAX_PX)).truncate().child(label))
        .when(unsaved, |el| {
            let dot = div().size(px(6.0)).rounded_full().bg(ink);
            el.child(dot.debug_selector(|| "tool-tab-unsaved".to_owned()))
        })
        .children(close_button)
        .on_click(move |_, window, cx| {
            let _ = weak.update(cx, |ws, cx| {
                if viewer.is_none_or(|generation| {
                    ws.browser_pane.bot_screen.viewer_generation() == generation
                }) {
                    select(ws, tab, window, cx);
                }
            });
        })
        .into_any_element()
}

/// Builds the 48px row shown above every tool.
pub(super) fn render_row(ws: &Ws, theme: &Theme, cx: &Cx<'_>) -> Div {
    let (all, front) = tabs(ws);
    let (weak_add, weak_hide) = (cx.weak_entity(), cx.weak_entity());
    let strip = div()
        .id("tool-tab-strip")
        .debug_selector(|| "tool-tab-strip".to_owned())
        .flex_1()
        .min_w_0()
        .flex()
        .items_center()
        .gap(px(4.0))
        .overflow_x_scroll()
        .track_scroll(&ws.browser_pane.tools.strip)
        .children(
            all.into_iter()
                .map(|tab| render_tab(ws, tab, tab == front, theme, cx)),
        );
    let more_handler: OverviewHandler = Rc::new(move |action, window, cx| {
        let _ = weak_hide.update(cx, |ws, cx| match action {
            OverviewAction::Close => {
                ws.workspace.overview.more_open = false;
                ws.handle_shell_action(ShellAction::ToggleOverview, window, cx);
            }
            other => ws.handle_overview_action(other, window, cx),
        });
    });
    div()
        .flex_none()
        .flex()
        .items_center()
        .w_full()
        .h(px(spacing::PORTAL_CHAT_BAR_HEIGHT))
        .px(px(8.0))
        .gap(px(4.0))
        .bg(theme.stage())
        .border_b_1()
        .border_color(theme.border_divider())
        .child(strip)
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .child(track_add_tool_trigger(
                    icon_button(
                        "tool-panel-add",
                        Icon::Plus,
                        13.0,
                        PANEL_TOOL_BUTTON_PX,
                        theme,
                    )
                    .debug_selector(|| "tool-panel-add".to_owned())
                    .on_click(move |_, window, cx| {
                        let _ = weak_add.update(cx, |ws, cx| open_add_menu(ws, window, cx));
                    }),
                ))
                .child(render_more_menu(
                    ws.workspace.overview.more_open,
                    theme,
                    &more_handler,
                )),
        )
}

/// Opens the menu listing every tool anchored `align="end" sideOffset={6}` below `+`
/// (falling back to the pointer when no trigger bounds were recorded yet).
pub(crate) fn open_add_menu(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) {
    let at = add_tool_anchor(window).unwrap_or_else(|| window.mouse_position());
    let menu = &mut state(ws).add_menu;
    *menu = menu.is_none().then_some(at);
    cx.notify();
}

/// Mounts the open menu onto `root`.
pub(crate) fn attach_add_menu(ws: &Ws, root: Div, theme: &Theme, cx: &Cx<'_>) -> Div {
    let Some(position) = ws.browser_pane.tools.add_menu else {
        return root;
    };
    let panel = &ws.browser_pane.tools;
    let browser_open = ws.browser_pane.mode == RightPaneMode::Browser;
    let mut rows: Vec<(Tab, bool)> = Vec::new();
    for tool in Tool::ALL {
        rows.push((Tab::Tool(*tool), panel.tabs().contains(tool)));
    }
    rows.insert(1.min(rows.len()), (Tab::Browser, browser_open));
    let weak_out = cx.weak_entity();
    let mut surface = menu_surface(theme)
        .min_w(px(224.0))
        .debug_selector(|| "tool-panel-add-menu".to_owned())
        .on_mouse_down_out(move |_, _, cx| {
            cx.stop_propagation();
            let _ = weak_out.update(cx, |ws, cx| {
                state(ws).add_menu = None;
                cx.notify();
            });
        })
        .child(
            menu_heading("OPEN IN THIS PANEL", theme)
                .debug_selector(|| "tool-panel-add-heading".to_owned()),
        );
    for (tab, checked) in rows {
        let (id, label, glyph) = tab.view();
        let id = format!("tool-add-{}", id.trim_start_matches("tool-tab-"));
        let (weak, sel) = (cx.weak_entity(), id.clone());
        surface = surface.child(
            menu_row(SharedString::from(id), label, Some(glyph), checked, theme)
                .debug_selector(move || sel.clone())
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    let _ = weak.update(cx, |ws, cx| {
                        state(ws).add_menu = None;
                        match tab {
                            Tab::Browser if !browser_open => {
                                crate::workspace_keys_extra::toggle_browser_pane(ws, window, cx);
                            }
                            tab => select(ws, tab, window, cx),
                        }
                    });
                }),
        );
    }
    let menu = deferred_anchored_menu(Anchor::TopRight, position, None, surface, POPOVER);
    root.child(menu.into_any_element())
}

#[cfg(test)]
mod icon_tests {
    use super::*;

    #[test]
    fn tool_tab_icons_match_portal_tab_overflow() {
        assert_eq!(Tool::Files.icon(), Icon::Files);
        assert_eq!(Tool::Terminal.icon(), Icon::Terminal);
        assert_eq!(Tool::Review.icon(), Icon::ArrowsHorizontal);
        assert_eq!(Tool::Artifact.icon(), Icon::FileText);
    }
}
