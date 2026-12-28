//! Right-click tab context menu.
//!
//! Uses `wings_i18n::generated::strings::*`, semantic `Theme` tokens,
//! `transparent_dismiss_backdrop`, and `z_order::deferred_layer` without any
//! `.absolute()` calls.

use std::cell::Cell;
use std::rc::Rc;
use wings_ui::scale::{design, px};

use gpui::{
    Anchor, App, BoxShadow, Deferred, Div, InteractiveElement, IntoElement, ParentElement,
    RenderOnce, SharedString, Stateful, StatefulInteractiveElement, Styled, Window, anchored, div,
    point, prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::spacing;
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::menu::{MENU_VIEWPORT_MARGIN, menu_row, menu_row_base, menu_separator, menu_surface};
use wings_ui::z_order;

use crate::frame::{PaneBudget, budgeted_pane_widths, should_show_tab_bar};
use crate::model::{
    ShellAction, ShellActionHandler, ShellState, TAB_COMMAND_PREFIX, TabItem, TabSubmenu,
};
use crate::overlays::{
    clamp_to_viewport, stop_mouse_down, transparent_dismiss_backdrop, viewport_effective_margin,
};

use super::{TAB_BAR_HEIGHT, TAB_BAR_PADDING_X, TAB_MAX_WIDTH, TAB_MIN_WIDTH};

/// Reserved width for trailing tab-bar controls (`+` button and chrome toggles).
const TRAILING_CHROME_RESERVE_PX: f32 = 140.0;
/// Gap between adjacent tab pills of the strip.
const TAB_PILL_GAP_PX: f32 = 4.0;
/// Room for ten projects before their list scrolls.
const FLYOUT_MAX_HEIGHT: f32 = 320.0;

/// The open tabs, pinned ones first, each knowing whether it is pinned.
pub(crate) fn tabs_in_order(state: &ShellState) -> Vec<TabItem> {
    let tabs = state.visual_tabs().into_iter();
    tabs.map(|tab| TabItem {
        pinned: state.is_tab_pinned(tab),
        ..tab.clone()
    })
    .collect()
}

/// Computes the top-left viewport anchor under the visible tab at `visible_index`.
pub(crate) fn tab_context_menu_anchor(
    visible_index: usize,
    visible_count: usize,
    viewport_w: f32,
    panes: PaneBudget,
) -> (f32, f32) {
    let y = spacing::PORTAL_WORKSPACE_INSET_TOP + TAB_BAR_HEIGHT;
    let rail = panes.rail_w;
    if !viewport_w.is_finite() || viewport_w <= 0.0 {
        let x = rail + 1.0 + TAB_BAR_PADDING_X;
        return (x.max(MENU_VIEWPORT_MARGIN), y);
    }
    let (eff_sb, eff_ov) = budgeted_pane_widths(viewport_w, panes);
    let strip_left = rail + 1.0 + eff_sb + TAB_BAR_PADDING_X;
    let strip_right =
        viewport_w - (spacing::PORTAL_WORKSPACE_INSET_END + 1.0 + eff_ov + TAB_BAR_PADDING_X);
    let available = (strip_right - strip_left - TRAILING_CHROME_RESERVE_PX).max(TAB_MIN_WIDTH);
    let count = visible_count.max(1) as f32;
    let tab_w = (available / count).clamp(TAB_MIN_WIDTH, TAB_MAX_WIDTH);
    let x = strip_left + (visible_index as f32) * (tab_w + TAB_PILL_GAP_PX);
    let max_x = (viewport_w - MENU_VIEWPORT_MARGIN).max(MENU_VIEWPORT_MARGIN);
    (x.clamp(MENU_VIEWPORT_MARGIN, max_x), y)
}

/// Availability and label projection for a tab's context menu rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TabContextMenuModel {
    pub(crate) pin_label: &'static str,
    pub(crate) can_close: bool,
    pub(crate) can_close_others: bool,
    pub(crate) can_close_right: bool,
    /// The tab shows a stored chat, not an empty draft.
    pub(crate) has_chat: bool,
}

pub(crate) fn tab_context_menu_model(
    state: &ShellState,
    tab_id: &str,
) -> Option<TabContextMenuModel> {
    let ordered = state.visual_tabs();
    let pos = ordered.iter().position(|tab| tab.id == tab_id)?;
    let tab = ordered[pos];
    let pinned = state.is_tab_pinned(tab);
    Some(TabContextMenuModel {
        // Matches Hermes Desktop `session-tile.tsx:1261-1271`: Pin toggles the chat session
        // in the sidebar rather than the tab strip; `can_close*` still honors legacy
        // `pinned_tab_ids` restored from `wings-tabs.json`.
        pin_label: if state.tab_chat.pinned {
            strings::SIDEBAR_ROW_UNPIN
        } else {
            strings::SIDEBAR_ROW_PIN
        },
        can_close: tab.closeable && !pinned,
        can_close_others: ordered
            .iter()
            .any(|other| other.id != tab_id && other.closeable && !state.is_tab_pinned(other)),
        can_close_right: ordered[pos + 1..]
            .iter()
            .any(|other| other.closeable && !state.is_tab_pinned(other)),
        has_chat: tab.has_session,
    })
}

fn context_menu_item(
    id: &'static str,
    label: &'static str,
    glyph: Option<Icon>,
    action: Option<ShellAction>,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Stateful<Div> {
    let Some(act) = action else {
        let icon_color = theme.text_tertiary();
        return menu_row_base(theme)
            .id(id)
            .debug_selector(move || id.to_owned())
            .opacity(theme.opacity_disabled())
            .when_some(glyph, |el, kind| {
                el.child(icon(kind, spacing::PORTAL_ICON_SIZE, icon_color))
            })
            .child(div().min_w_0().flex_shrink(1.0).child(label));
    };
    let handler = on_action.clone();
    menu_row(id, label, glyph, false, theme)
        .debug_selector(move || id.to_owned())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            handler(act.clone(), window, cx);
        })
}

const FLYOUT_GAP: f32 = 4.0;
const MENU_WIDTH: f32 = 256.0;
const SWATCH: f32 = 18.0;
const SWATCH_GAP: f32 = 6.0;
const SWATCH_COLUMNS: usize = 6;

fn command(verb: &str, tab_id: &str) -> ShellAction {
    ShellAction::RunCommand(format!("{TAB_COMMAND_PREFIX}{verb}:{tab_id}"))
}

fn nav_tab_item(
    menu_id: &'static str,
    label: impl Into<String>,
    action: Option<ShellAction>,
    theme: &Theme,
    on_action: &ShellActionHandler,
    el: impl gpui::IntoElement,
) -> wings_ui::menu_nav::NavRow {
    match action {
        Some(act) => wings_ui::menu_nav::item(
            menu_id,
            label,
            theme.floating_hover(),
            wings_ui::menu_nav::weak_action(on_action, act),
            el,
        ),
        None => wings_ui::menu_nav::disabled_item(menu_id, label, el),
    }
}

/// The colors a chat can have, and a way back to none.
fn color_flyout(state: &ShellState, tab_id: &str, theme: &Theme, act: &ShellActionHandler) -> Div {
    let sub_id = "portal-tab-color-submenu";
    let chat = &state.tab_chat;
    let mut grid = div().flex().flex_col().gap(px(SWATCH_GAP));
    for (row, colors) in chat.colors.chunks(SWATCH_COLUMNS).enumerate() {
        let mut line = div().flex().gap(px(SWATCH_GAP));
        for (col, color) in colors.iter().enumerate() {
            let at = row * SWATCH_COLUMNS + col;
            let (id, handler) = (format!("portal-tab-color-{at}"), act.clone());
            let (selector, pick) = (id.clone(), command(&format!("color-{at}"), tab_id));
            let nav_pick = pick.clone();
            let (fill, gap) = (*color, theme.elevated());
            let swatch = div()
                .id(SharedString::from(id))
                .debug_selector(move || selector.clone())
                .size(px(SWATCH))
                .rounded_full()
                .bg(fill)
                .cursor_pointer()
                .when(chat.color == Some(at), |el| {
                    el.border_2().border_color(gap).shadow(vec![BoxShadow {
                        color: fill,
                        offset: point(px(0.0), px(0.0)),
                        blur_radius: px(0.0),
                        spread_radius: px(1.0),
                        inset: false,
                    }])
                })
                .hover(move |s| s.border_2().border_color(gap))
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    handler(pick.clone(), window, cx);
                });
            line = line.child(
                nav_tab_item(
                    sub_id,
                    format!("color {at}"),
                    Some(nav_pick),
                    theme,
                    act,
                    swatch,
                )
                .compact(),
            );
        }
        grid = grid.child(line);
    }
    let none_cmd = command("color-none", tab_id);
    let none = context_menu_item(
        "portal-tab-color-none",
        strings::SIDEBAR_PROJECTS_NO_COLOR,
        Some(Icon::Cancel),
        Some(none_cmd.clone()),
        theme,
        act,
    );
    let none_nav = nav_tab_item(
        sub_id,
        strings::SIDEBAR_PROJECTS_NO_COLOR,
        Some(none_cmd),
        theme,
        act,
        none.mt(px(SWATCH_GAP)),
    );
    let surface = menu_surface(theme).min_w(px(0.0)).p(px(8.0));
    surface
        .child(grid)
        .child(none_nav)
        .child(wings_ui::menu_nav::submenu_marker(
            sub_id,
            wings_ui::menu_nav::weak_action(act, command("menu-close", tab_id)),
        ))
}

fn project_flyout(
    state: &ShellState,
    tab_id: &str,
    theme: &Theme,
    act: &ShellActionHandler,
) -> Div {
    let sub_id = "portal-tab-project-submenu";
    let projects = &state.tab_chat.projects;
    let mut list = div().flex().flex_col();
    for (at, (name, current)) in projects.iter().enumerate() {
        let (handler, pick) = (act.clone(), command(&format!("project-{at}"), tab_id));
        let nav_pick = (!*current).then(|| pick.clone());
        let id = format!("portal-tab-project-{at}");
        let selector = id.clone();
        let row = menu_row(
            SharedString::from(id),
            name.clone(),
            Some(Icon::Folder),
            *current,
            theme,
        )
        .debug_selector(move || selector.clone())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            handler(pick.clone(), window, cx);
        });
        list = list.child(nav_tab_item(
            sub_id,
            name.clone(),
            nav_pick,
            theme,
            act,
            row,
        ));
    }
    // Matches Hermes Desktop `session-actions-menu.tsx:411-444` (literal string, not in i18n).
    if projects.iter().any(|(_, current)| *current) {
        const REMOVE_LABEL: &str = "Remove from project";
        let (handler, pick) = (act.clone(), command("project-none", tab_id));
        let row = menu_row(
            "portal-tab-project-none",
            REMOVE_LABEL,
            Some(Icon::Close),
            false,
            theme,
        )
        .debug_selector(|| "portal-tab-project-none".to_owned())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            handler(pick.clone(), window, cx);
        });
        list = list.child(nav_tab_item(
            sub_id,
            REMOVE_LABEL,
            Some(command("project-none", tab_id)),
            theme,
            act,
            row,
        ));
    }
    menu_surface(theme)
        .child(wings_ui::menu_nav::scroll_box(
            sub_id,
            "portal-tab-projects",
            FLYOUT_MAX_HEIGHT,
            list,
        ))
        .child(wings_ui::menu_nav::submenu_marker(
            sub_id,
            wings_ui::menu_nav::weak_action(act, command("menu-close", tab_id)),
        ))
}

/// A row that opens a second menu beside it, on hover or click.
fn flyout_row(
    id: &'static str,
    label: &'static str,
    glyph: Icon,
    which: TabSubmenu,
    usable: bool,
    (state, tab_id): (&ShellState, &str),
    (theme, act): (&Theme, &ShellActionHandler),
) -> Div {
    let verb = match which {
        TabSubmenu::Color => "menu-color",
        TabSubmenu::Project => "menu-project",
    };
    let open = usable && state.tab_chat.open == Some(which);
    let show = usable.then(|| command(verb, tab_id));
    let (hover, on_hover) = (show.clone(), act.clone());
    let chevron = icon(Icon::ChevronRight, 12.0, theme.text_tertiary()).ml_auto();
    let nav_show = show.clone();
    let row = context_menu_item(id, label, Some(glyph), show, theme, act)
        .w_full()
        .child(chevron)
        .when(open, |el| el.bg(theme.floating_hover()))
        .on_hover(move |over, window, cx| {
            if let Some(show) = hover.clone().filter(|_| *over && !open) {
                on_hover(show, window, cx);
            }
        });
    let row = match nav_show {
        Some(cmd) => {
            let c_open = cmd.clone();
            nav_tab_item("portal-tab-context-menu", label, Some(cmd), theme, act, row)
                .submenu(wings_ui::menu_nav::weak_action(act, c_open))
        }
        None => nav_tab_item("portal-tab-context-menu", label, None, theme, act, row),
    };
    let flyout = open.then(|| {
        let panel = match which {
            TabSubmenu::Color => color_flyout(state, tab_id, theme, act),
            TabSubmenu::Project => project_flyout(state, tab_id, theme, act),
        };
        let panel = panel
            .font_family(wings_ui::faces::body())
            .font_weight(Theme::weight_regular())
            .occlude()
            .on_any_mouse_down(stop_mouse_down);
        let at = anchored()
            .anchor(Anchor::TopLeft)
            .offset(point(px(FLYOUT_GAP), px(-FLYOUT_GAP)))
            .snap_to_window_with_margin(px(MENU_VIEWPORT_MARGIN))
            .child(panel);
        z_order::deferred_layer(at, z_order::POPOVER + 2)
    });
    // The panel starts at the row's right end.
    div()
        .w_full()
        .flex()
        .justify_end()
        .child(row)
        .children(flyout)
}

/// Builds the menu of `tab_id` with the rows of a sidebar chat plus those of the strip
/// (`session-actions-menu.tsx`), or `None` when the tab is gone.
pub(crate) fn build_tab_context_menu_surface(
    state: &ShellState,
    tab_id: &str,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Option<Div> {
    use strings as s;
    let model = tab_context_menu_model(state, tab_id)?;
    let id = tab_id.to_owned();
    let has = model.has_chat;
    let chat = |verb: &str| has.then(|| command(verb, tab_id));
    let row = |el_id, label, glyph, action: Option<ShellAction>| {
        let el = context_menu_item(el_id, label, glyph, action.clone(), theme, on_action);
        nav_tab_item(
            "portal-tab-context-menu",
            label,
            action,
            theme,
            on_action,
            el,
        )
    };
    let flyout = |el_id, label, glyph, which, usable| {
        flyout_row(
            el_id,
            label,
            glyph,
            which,
            usable,
            (state, tab_id),
            (theme, on_action),
        )
    };
    let (read, read_icon) = if state.tab_chat.unread {
        (s::SIDEBAR_ROW_MARK_READ, Icon::MailOpen)
    } else {
        (s::SIDEBAR_ROW_MARK_UNREAD, Icon::Mail)
    };
    let (pencil, folder) = (Some(Icon::Pencil), Icon::Folder);
    let mut rows = vec![
        row(
            "portal-tab-ctx-window",
            s::SIDEBAR_ROW_NEW_WINDOW,
            Some(Icon::ExternalLink),
            chat("window"),
        )
        .into_any_element(),
        menu_separator(theme).into_any_element(),
    ];
    // Matches Hermes Desktop `session-actions-menu.tsx:664-682`: omit (do not disable) Rename
    // on a canonical Bot Chat tab.
    if !state.tab_chat.canonical_bot {
        rows.push(
            row(
                "portal-tab-ctx-rename",
                s::SIDEBAR_ROW_RENAME,
                pencil,
                chat("rename"),
            )
            .into_any_element(),
        );
    }
    rows.extend([
        row(
            "portal-tab-ctx-pin",
            model.pin_label,
            Some(Icon::Pin),
            chat("pin"),
        )
        .into_any_element(),
        row(
            "portal-tab-ctx-unread",
            read,
            Some(read_icon),
            chat("unread").filter(|_| state.tab_chat.unread),
        )
        .into_any_element(),
        flyout(
            "portal-tab-ctx-color",
            s::SIDEBAR_PROJECTS_MENU_APPEARANCE,
            Icon::ColorsSwatch,
            TabSubmenu::Color,
            has,
        )
        .into_any_element(),
        row(
            "portal-tab-ctx-copy-id",
            s::SIDEBAR_ROW_COPY_ID,
            Some(Icon::Copy),
            chat("copy-id"),
        )
        .into_any_element(),
        menu_separator(theme).into_any_element(),
        row(
            "portal-tab-ctx-branch",
            s::SIDEBAR_ROW_BRANCH_FROM,
            Some(Icon::GitBranch),
            chat("branch"),
        )
        .into_any_element(),
        row(
            "portal-tab-ctx-export",
            s::SIDEBAR_ROW_EXPORT,
            Some(Icon::Updates),
            chat("export"),
        )
        .into_any_element(),
        flyout(
            "portal-tab-ctx-project",
            s::SIDEBAR_PROJECTS_MOVE_TO_PROJECT,
            folder,
            TabSubmenu::Project,
            has && !state.tab_chat.projects.is_empty(),
        )
        .into_any_element(),
        menu_separator(theme).into_any_element(),
        row(
            "portal-tab-ctx-reload",
            s::ZONES_RELOAD,
            Some(Icon::UpdatesSync),
            chat("reload"),
        )
        .into_any_element(),
        row(
            "portal-tab-ctx-close",
            s::COMMON_CLOSE,
            Some(Icon::Close),
            model.can_close.then(|| ShellAction::CloseTab(id.clone())),
        )
        .into_any_element(),
        row(
            "portal-tab-ctx-close-others",
            s::ZONES_CLOSE_OTHERS,
            Some(Icon::CopyX),
            model
                .can_close_others
                .then(|| ShellAction::CloseOtherTabs(id.clone())),
        )
        .into_any_element(),
        row(
            "portal-tab-ctx-close-right",
            s::ZONES_CLOSE_TO_RIGHT,
            Some(Icon::ArrowRight),
            model
                .can_close_right
                .then(|| ShellAction::CloseTabsToRight(id.clone())),
        )
        .into_any_element(),
        row(
            "portal-tab-ctx-close-all",
            s::ZONES_CLOSE_ALL,
            Some(Icon::Delete),
            (model.can_close || model.can_close_others).then(|| command("close-all", "")),
        )
        .into_any_element(),
    ]);
    // Matches Hermes Desktop `chat-agent-tab.tsx:67-94` and `session-actions-menu.tsx:908`.
    if let Some(compact) = state.tab_chat.agent_name_compact {
        let (label, glyph) = if compact {
            (s::CHAT_AGENT_CHIP_SHOW_AGENT_NAME, Icon::Eye)
        } else {
            (s::CHAT_AGENT_CHIP_HIDE_AGENT_NAME, Icon::EyeOff)
        };
        rows.push(menu_separator(theme).into_any_element());
        rows.push(
            row(
                "portal-tab-ctx-agent-name",
                label,
                Some(glyph),
                Some(command("toggle-agent-name", &id)),
            )
            .into_any_element(),
        );
    }
    rows.extend([
        menu_separator(theme).into_any_element(),
        row(
            "portal-tab-ctx-archive",
            s::SIDEBAR_ROW_ARCHIVE,
            Some(Icon::Archive),
            chat("archive"),
        )
        .into_any_element(),
        {
            let act = chat("delete");
            let el = context_menu_item(
                "portal-tab-ctx-delete",
                s::COMMON_DELETE,
                Some(Icon::Trash),
                act.clone(),
                theme,
                on_action,
            )
            .text_color(theme.text_danger());
            nav_tab_item(
                "portal-tab-context-menu",
                s::COMMON_DELETE,
                act,
                theme,
                on_action,
                el,
            )
            .into_any_element()
        },
        menu_separator(theme).into_any_element(),
        row(
            "portal-tab-ctx-hide-bar",
            s::SIDEBAR_ROW_HIDE_TAB_BAR,
            Some(Icon::EyeOff),
            Some(ShellAction::ToggleTabBar),
        )
        .into_any_element(),
    ]);
    let surface = menu_surface(theme)
        .debug_selector(|| "portal-tab-context-menu".to_string())
        .min_w(px(MENU_WIDTH))
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular())
        .on_any_mouse_down(stop_mouse_down)
        .children(rows);
    Some(surface.child(wings_ui::menu_nav::marker("portal-tab-context-menu")))
}

#[derive(IntoElement)]
struct AnchoredTabContextMenu {
    surface: Div,
    visible_index: usize,
    visible_count: usize,
    panes: PaneBudget,
    /// Where the pointer was.
    pointer: Option<(f32, f32)>,
}

impl RenderOnce for AnchoredTabContextMenu {
    fn render(self, window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let vw = design(window.viewport_size().width);
        let (ax, ay) =
            tab_context_menu_anchor(self.visible_index, self.visible_count, vw, self.panes);
        let pad = viewport_effective_margin(MENU_VIEWPORT_MARGIN, window.client_inset());
        let ax = if vw.is_finite() && vw > 0.0 {
            ax.clamp(pad, (vw - pad).max(pad))
        } else {
            ax
        };
        let content = clamp_to_viewport(MENU_VIEWPORT_MARGIN, div().occlude().child(self.surface));
        let (ax, ay, gap) = self.pointer.map_or((ax, ay, 6.0), |(x, y)| (x, y, 0.0));
        anchored()
            .anchor(Anchor::TopLeft)
            .position(point(px(ax), px(ay)))
            .offset(point(px(0.0), px(gap)))
            .snap_to_window_with_margin(px(MENU_VIEWPORT_MARGIN))
            .child(content)
    }
}

/// Renders the transparent click-away backdrop and deferred anchored right-click
/// context menu when `state.tab_context_menu` names an open tab while shown.
pub(crate) fn render_tab_context_menu(
    state: &ShellState,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Option<[Deferred; 2]> {
    if !should_show_tab_bar(state) {
        return None;
    }
    let tab_id = state.tab_context_menu.as_deref()?;
    let surface = build_tab_context_menu_surface(state, tab_id, theme, on_action)?;
    let visible = tabs_in_order(state);
    let visible_index = visible.iter().position(|tab| tab.id == tab_id).unwrap_or(0);
    let visible_count = visible.len().max(1);
    let fired = Rc::new(Cell::new(false));
    let dismiss_handler = on_action.clone();
    let dismiss: ShellActionHandler = Rc::new(move |action, window, cx| {
        if !fired.replace(true) {
            dismiss_handler(action, window, cx);
        }
    });
    let backdrop = transparent_dismiss_backdrop(
        z_order::POPOVER_BACKDROP,
        true,
        ShellAction::DismissTabMenu,
        theme,
        &dismiss,
    );
    let panes = PaneBudget {
        rail_w: state.docked_rail_width(),
        has_sidebar: state.docks(crate::narrow::Side::Left),
        sidebar_w: state.sidebar_width,
        has_overview: state.overview_open && state.docks(crate::narrow::Side::Right),
        overview_w: state.overview_width,
    };
    let menu = z_order::deferred_layer(
        AnchoredTabContextMenu {
            surface,
            visible_index,
            visible_count,
            panes,
            pointer: state.tab_context_anchor,
        },
        z_order::POPOVER + 1,
    );
    Some([backdrop, menu])
}
