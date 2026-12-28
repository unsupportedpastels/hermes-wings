//! Chooses what the docked right-hand slot shows and frames it.

use wings_ui::scale::px;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};

use gpui::{
    AnyElement, Div, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div,
};
use wings_i18n::generated::strings as s;
use wings_overview::view::render_overview_body;
use wings_shell::frame::ShellFrame;
use wings_shell::narrow::Side;
use wings_tokens::generated::{
    font_size as fs, font_weight, line_height_px as lh, radius, spacing,
};
use wings_ui::Theme;
use wings_ui::icon::icon;

use super::{Cx, Tool, Ws, artifacts, files, keys, resize, review, tabs, terminal};
use crate::workspace::workspace_panes;
use crate::workspace_actions::browser_pane::{RightPaneMode, bot_screen, view as browser_view};
use crate::workspace_mutations::group_chat_glue::overview as group_overview;

#[cfg(test)]
#[path = "sheet_body_tests.rs"]
mod sheet_body_tests;

/// Attaches whatever the right-hand slot shows: a tool, the Browser or Screen pane, or Overview.
pub(crate) fn attach_right_slot(
    ws: &Ws,
    mut sf: ShellFrame,
    overview_open: bool,
    theme: &Theme,
    cx: &Cx<'_>,
) -> ShellFrame {
    let bp = &ws.browser_pane;
    let has_tabs = !bp.tools.tabs().is_empty();
    let mut width = bp.width_px;
    let (content, has_webview): (AnyElement, bool) = if let Some(tool) = bp.tools.front() {
        match tool {
            Tool::Files => (files::view::render(ws, theme, cx).into_any_element(), false),
            Tool::Terminal => (
                terminal::view::render(ws, theme, cx).into_any_element(),
                false,
            ),
            Tool::Review => (
                review::view::render(ws, theme, cx).into_any_element(),
                false,
            ),
            Tool::Artifact => (
                artifacts::view::render(ws, theme, cx).into_any_element(),
                ws.inline_preview.is_artifact_webview_open(),
            ),
        }
    } else {
        match bp.mode {
            RightPaneMode::Browser => (
                browser_view::render_browser_pane(ws, theme, cx).into_any_element(),
                bp.error.is_none() && (bp.native_view().is_some() || bp.is_host_open()),
            ),
            RightPaneMode::BotScreen => {
                width = bot_screen::pane_width_px(width);
                (
                    bot_screen::render_bot_screen_pane(ws, theme, cx).into_any_element(),
                    bp.bot_screen.is_open() && !bp.bot_screen.has_error(),
                )
            }
            RightPaneMode::Closed if overview_open && has_tabs => {
                (overview_body(ws, theme, cx).into_any_element(), false)
            }
            RightPaneMode::Closed if overview_open => {
                // A lone sheet supplies its own surface and has no tab strip. Keep it
                // in the Overview slot so the sheet still owns focus and dismissal.
                let pane = if ws.shell.docks(Side::Right) {
                    workspace_panes::build_overview(ws, theme, cx)
                } else {
                    overview_body(ws, theme, cx).bg(theme.transparent())
                };
                let pane = keys::watch_right(ws, pane);
                return sf.overview(tabs::attach_add_menu(ws, pane, theme, cx));
            }
            RightPaneMode::Closed => return sf,
        }
    };
    if has_webview {
        let (_, corners) = crate::secondary::reveal::docked_tool_corner_mask(
            ws.shell.rail_docks(),
            true,
            ws.shell.docks(Side::Right),
            ws.shell.mirrored_dock(),
        );
        sf = sf.mask_frame_corners(corners);
    }
    if !has_tabs {
        let pane = keys::watch_right(ws, div().size_full().child(content));
        return sf.right_pane(pane, Some(width));
    }
    let width = bp.tools.width();
    let is_side_pane = matches!(
        bp.tools.front(),
        Some(Tool::Files | Tool::Review | Tool::Artifact)
    );
    let panel_bg = if is_side_pane {
        // `portal-artwork.css:363-371`: side tool panes use `--portal-sidebar-panel-background`
        // plus `--artwork-panel-noise`.
        wings_sidebar::panel_background(theme)
    } else {
        theme.stage()
    };
    let panel = div()
        .debug_selector(|| "tool-panel".to_owned())
        .relative()
        .size_full()
        .min_w_0()
        .min_h_0()
        .flex()
        .flex_col()
        .overflow_hidden()
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular())
        .bg(panel_bg)
        .text_color(theme.text_primary())
        .children(
            is_side_pane
                .then(|| wings_sidebar::panel_grain_layer(theme))
                .flatten(),
        )
        .child(tabs::render_row(ws, theme, cx))
        .child(div().flex_1().min_h_0().w_full().child(content));
    let panel = keys::watch_right(ws, panel);
    let weak = cx.weak_entity();
    sf.right_pane(tabs::attach_add_menu(ws, panel, theme, cx), Some(width))
        .tool_resize(move |width, cx| {
            let _ = weak.update(cx, |ws, cx| resize(ws, width, cx));
        })
}

fn overview_body(ws: &Ws, theme: &Theme, cx: &Cx<'_>) -> Div {
    if let Some(group) = group_overview::render(ws, false, theme, cx) {
        return group;
    }
    let weak = cx.weak_entity();
    render_overview_body(&ws.workspace.overview, theme, move |action, window, cx| {
        let _ = weak.update(cx, |ws, cx| ws.handle_overview_action(action, window, cx));
    })
}

/// Title block shared by the tools: a display title, a quiet line under it, and actions.
pub(super) fn render_header(
    title: impl Into<SharedString>,
    subtitle: Option<SharedString>,
    actions: Vec<AnyElement>,
    theme: &Theme,
) -> Div {
    let title = div()
        .truncate()
        .font_family(wings_ui::faces::display())
        .text_size(px(fs::PORTAL_TYPE_DISPLAY_LG_SIZE))
        .line_height(px(fs::PORTAL_TYPE_DISPLAY_LG_SIZE * 1.1))
        .child(title.into());
    let subtitle = subtitle.map(|text| {
        div()
            .truncate()
            .text_size(px(fs::PORTAL_TYPE_META_SIZE))
            .line_height(px(fs::PORTAL_TYPE_META_SIZE * 1.4))
            .font_weight(gpui::FontWeight(f32::from(
                font_weight::PORTAL_WEIGHT_LIGHT,
            )))
            .text_color(theme.text_tertiary())
            .child(text)
    });
    div()
        .flex_none()
        .w_full()
        .flex()
        .items_start()
        .gap(px(6.0))
        .pt(px(20.0))
        .px(px(20.0))
        .pb(px(12.0))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(title)
                .children(subtitle),
        )
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(2.0))
                .pt(px(4.0))
                .children(actions),
        )
}

/// Centered message for empty, loading, and failed states, with an optional retry.
pub(super) fn render_notice(
    title: &'static str,
    body: Option<SharedString>,
    action: Option<AnyElement>,
    theme: &Theme,
) -> Div {
    div()
        .debug_selector(|| "tool-panel-notice".to_owned())
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(spacing::PORTAL_SPACE_TIGHT))
        .px(px(24.0))
        .text_center()
        .text_size(px(fs::PORTAL_TYPE_UI_SIZE))
        .line_height(px(lh::PORTAL_SIDEBAR_ROW_LINE))
        .child(div().text_color(theme.text_primary()).child(title))
        .children(body.map(|b| div().text_color(theme.text_tertiary()).child(b)))
        .children(action)
}

/// Quiet text button that runs `on_click` against the workspace.
pub(super) fn text_button(
    id: &'static str,
    label: &'static str,
    theme: &Theme,
    cx: &Cx<'_>,
    on_click: impl Fn(&mut Ws, &mut Window, &mut Cx<'_>) + 'static,
) -> AnyElement {
    use wings_ui::controls::{ButtonSize, ButtonVariant, button};
    let weak = cx.weak_entity();
    button(id, label, ButtonVariant::Secondary, ButtonSize::Sm, theme)
        .debug_selector(move || id.to_owned())
        .on_click(move |_, window, cx| {
            let _ = weak.update(cx, |ws, cx| on_click(ws, window, cx));
        })
        .into_any_element()
}

/// 24px icon action with a tooltip, tinted while `on`.
pub(super) fn action_button(
    id: &'static str,
    glyph: wings_icons::generated::Icon,
    label: &'static str,
    on: bool,
    theme: &Theme,
    cx: &Cx<'_>,
    on_click: impl Fn(&mut Ws, &mut Window, &mut Cx<'_>) + 'static,
) -> AnyElement {
    let weak = cx.weak_entity();
    let ink = if on {
        theme.text_primary()
    } else {
        theme.text_tertiary()
    };
    let hover = theme.control_hover();
    let tip_theme = *theme;
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .flex_none()
        .size(px(24.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .cursor_pointer()
        .hover(move |st| st.bg(hover))
        .child(icon(glyph, 13.0, ink))
        .timed_tooltip(TipKind::Default, move |_, cx| {
            browser_view::tooltip(label, tip_theme, cx)
        })
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            let _ = weak.update(cx, |ws, cx| on_click(ws, window, cx));
        })
        .into_any_element()
}

/// Shortens a folder for display: the home folder becomes `~` and long paths lose their middle.
pub(super) fn short_path(path: &str, width_px: f32) -> SharedString {
    let mut shown = path.to_owned();
    for home in ["/home/", "/Users/"] {
        if let Some(rest) = path.strip_prefix(home) {
            shown = rest
                .find('/')
                .map_or_else(|| "~".to_owned(), |i| format!("~{}", &rest[i..]));
        }
    }
    let max = ((width_px / (fs::PORTAL_TYPE_META_SIZE * 0.52)) as usize).max(12);
    let chars: Vec<char> = files::api::display_text(&shown, 4_096).chars().collect();
    if chars.len() <= max {
        return chars.into_iter().collect::<String>().into();
    }
    let keep = max - 1;
    let tail = (keep * 6).div_ceil(10);
    let head: String = chars[..keep - tail].iter().collect();
    let end: String = chars[chars.len() - tail..].iter().collect();
    format!("{head}…{end}").into()
}

/// Message for a missing gateway connection.
pub(crate) const OFFLINE: &str = s::NOTIFICATIONS_ERRORS_GATEWAY_NOT_CONNECTED;
