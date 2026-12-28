//! Terminal tool layout: the row of terminals above the one in front, and its menus.

use gpui::{
    Anchor, AnyElement, Div, ExternalPaths, FontWeight, Hsla, InteractiveElement, IntoElement,
    MouseButton, ParentElement, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder,
};
use wings_i18n::generated::strings as s;
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size as fs, line_height_px as lh, radius};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::menu::{
    deferred_anchored_menu, menu_heading, menu_row, menu_separator, menu_surface,
};
use wings_ui::menu_nav;
use wings_ui::scale::px;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};
use wings_ui::z_order::POPOVER;

use super::super::files::api::display_text;
use super::super::view::{OFFLINE, action_button, render_notice, text_button};
use super::super::{Cx, Tool, Ws, close as close_tool, state, warn};
use super::drop::drop_paths;
use super::machines;
use super::pane::Status;
use super::{
    Menu, Renaming, Source, Tab, begin_rename, close, close_all, close_others, create, select,
};
use crate::workspace_actions::browser_pane::view as browser_view;
use crate::workspace_keys::primary_cmd_mod;

const RAIL_HEIGHT_PX: f32 = 40.0;
const PILL_HEIGHT_PX: f32 = 28.0;
const PILL_MAX_PX: f32 = 224.0;
const NAME_FIELD_PX: f32 = 160.0;
const READ_ONLY_TEXT_MIN_PX: f32 = 180.0;

fn new_terminal(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) {
    if !create(ws, window, cx) {
        warn(ws, OFFLINE, None, cx);
    }
}

pub(crate) fn render(ws: &Ws, theme: &Theme, cx: &Cx<'_>) -> Div {
    let terminal = &ws.browser_pane.tools.terminal;
    let pane = div()
        .debug_selector(|| "terminal-pane".to_owned())
        .size_full()
        .min_h_0()
        .flex()
        .flex_col();
    let Some(front) = terminal.front() else {
        let retry = text_button(
            "terminal-retry",
            s::RIGHT_SIDEBAR_TRY_AGAIN,
            theme,
            cx,
            new_terminal,
        );
        return pane.child(render_notice(OFFLINE, None, Some(retry), theme));
    };
    let (weak, shown) = (cx.weak_entity(), front.read(cx));
    let screen =
        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(front.clone())
            .when(shown.launch.is_some(), |el| {
                el.on_drop::<ExternalPaths>(move |paths, window, cx| {
                    cx.stop_propagation();
                    let _ = weak.update(cx, |ws, cx| drop_paths(ws, paths.paths(), window, cx));
                })
            });
    let (read_only, surface) = (shown.status == Status::ReadOnly, shown.palette.surface);
    let pane = pane
        .child(render_rail(ws, theme, cx))
        .when(read_only, |el| {
            el.child(render_read_only(surface, theme, cx))
        })
        .child(screen);
    attach_menu(ws, pane, theme, cx)
}

fn render_rail(ws: &Ws, theme: &Theme, cx: &Cx<'_>) -> Div {
    let terminal = &ws.browser_pane.tools.terminal;
    let mut hosts = terminal.tabs.iter().filter_map(Tab::connection);
    let first = hosts.next();
    let mixed = hosts.any(|h| Some(h) != first);
    let pills = terminal.tabs.iter().enumerate().map(|(i, tab)| {
        let active = tab.id == terminal.active;
        let renaming = terminal.renaming.as_ref().filter(|r| r.id == tab.id);
        match renaming {
            Some(renaming) => render_name_field(renaming, theme),
            None => render_pill(tab, i, active, mixed, theme, cx),
        }
    });
    let strip = div()
        .id("terminal-rail")
        .debug_selector(|| "terminal-rail".to_owned())
        .flex_1()
        .min_w_0()
        .flex()
        .items_center()
        .gap(px(2.0))
        .overflow_x_scroll()
        .children(pills)
        .child(render_new(ws, theme, cx));
    div()
        .flex_none()
        .w_full()
        .h(px(RAIL_HEIGHT_PX))
        .px(px(10.0))
        .flex()
        .items_center()
        .gap(px(4.0))
        .border_b_1()
        .border_color(theme.border_divider())
        .child(strip)
}

/// Opens a terminal, or with several machines lets the user pick where.
fn render_new(ws: &Ws, theme: &Theme, cx: &Cx<'_>) -> Div {
    let new = s::RIGHT_SIDEBAR_TERMINAL_NEW;
    let plus = action_button(
        "terminal-new",
        Icon::Plus,
        new,
        false,
        theme,
        cx,
        new_terminal,
    );
    let row = div().flex_none().flex().items_center().child(plus);
    if machines::choices(ws).is_empty() {
        return row;
    }
    let (weak, hover) = (cx.weak_entity(), theme.control_hover());
    let click = weak.clone();
    let label = s::RIGHT_SIDEBAR_TERMINAL_NEW_ON;
    let tip = *theme;
    let more = div()
        .id("terminal-new-on")
        .debug_selector(|| "terminal-new-on".to_owned())
        .flex_none()
        .h(px(28.0))
        .w(px(16.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .cursor_pointer()
        .hover(move |st| st.bg(hover))
        .child(icon(Icon::ChevronDown, 10.0, theme.text_quaternary()))
        .timed_tooltip(TipKind::Default, move |_, cx| {
            browser_view::tooltip(label, tip, cx)
        })
        .on_click(move |e, _, cx| {
            cx.stop_propagation();
            let at = e.position();
            let _ = click.update(cx, |ws, cx| machines::open_menu(ws, at, cx));
        });
    row.child(menu_nav::track_trigger("terminal-machine-menu", more))
        .on_mouse_down(MouseButton::Right, move |e, _, cx| {
            cx.stop_propagation();
            let _ = weak.update(cx, |ws, cx| machines::open_menu(ws, e.position, cx));
        })
}

/// The machines a new terminal can run on.
fn render_machines(ws: &Ws, theme: &Theme, cx: &Cx<'_>) -> Div {
    let mut surface =
        menu_surface(theme).child(menu_heading(s::RIGHT_SIDEBAR_TERMINAL_NEW_ON, theme));
    for (i, (id, label)) in machines::choices(ws).into_iter().enumerate() {
        let glyph = if ws.workspace.sidebar.is_cloud_connection(&id) {
            Icon::Cloud
        } else {
            Icon::Monitor
        };
        let label = display_text(&label, 80);
        let nav_label = label.to_string();
        let row = menu_row(("terminal-machine", i), label, Some(glyph), false, theme);
        let (weak, weak_nav) = (cx.weak_entity(), cx.weak_entity());
        let id_nav = id.clone();
        let row = row
            .debug_selector(move || format!("terminal-machine-{i}"))
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                let _ = weak.update(cx, |ws, cx| {
                    state(ws).terminal.menu = None;
                    machines::open_on(ws, &id, window, cx);
                    cx.notify();
                });
            });
        surface = surface.child(menu_nav::item(
            "terminal-machine-menu",
            nav_label,
            theme.floating_hover(),
            move |window, cx| {
                let _ = weak_nav.update(cx, |ws, cx| {
                    state(ws).terminal.menu = None;
                    machines::open_on(ws, &id_nav, window, cx);
                    cx.notify();
                });
            },
            row,
        ));
    }
    surface
}

fn render_pill(
    tab: &Tab,
    index: usize,
    active: bool,
    mixed: bool,
    theme: &Theme,
    cx: &Cx<'_>,
) -> AnyElement {
    let id = tab.id;
    let ink = if active {
        theme.text_primary()
    } else {
        theme.text_tertiary()
    };
    // Terminals on several machines say which one each runs on.
    let host = tab.connection().filter(|_| mixed).map(|host| {
        div()
            .truncate()
            .text_color(theme.text_tertiary())
            .child(display_text(&format!("· {host}"), 64))
    });
    let (glyph, tint) = match &tab.source {
        Source::Shell(_) => (Icon::Terminal, ink),
        Source::Agent { .. } if active => (Icon::AgentRobot, ink),
        Source::Agent { .. } => (Icon::AgentRobot, theme.text_brand()),
    };
    let selector = format!("terminal-tab-{index}");
    let hover = theme.control_hover();
    let (weak, weak_middle, weak_menu) = (cx.weak_entity(), cx.weak_entity(), cx.weak_entity());
    div()
        .id(SharedString::from(format!("terminal-tab:{id}")))
        .debug_selector(move || selector.clone())
        .flex_none()
        .max_w(px(PILL_MAX_PX))
        .h(px(PILL_HEIGHT_PX))
        .px(px(10.0))
        .flex()
        .items_center()
        .gap(px(6.0))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .text_size(px(fs::PORTAL_TYPE_COMPACT_SIZE))
        .line_height(px(lh::PORTAL_SIDEBAR_ROW_LINE))
        .text_color(ink)
        .cursor_pointer()
        .when(active, |el| el.bg(theme.control_hover()))
        .when(!active, |el| el.hover(move |st| st.bg(hover)))
        .child(icon(glyph, 14.0, tint))
        .child(
            div()
                .min_w_0()
                .truncate()
                .child(display_text(&tab.title(cx), 64)),
        )
        .children(host)
        .on_click(move |event, window, cx| {
            let ends = primary_cmd_mod(event.modifiers(), cfg!(target_os = "macos"));
            let _ = weak.update(cx, |ws, cx| {
                if ends {
                    close(ws, id, window, cx);
                } else {
                    select(ws, id, window, cx);
                }
            });
        })
        .on_mouse_down(MouseButton::Middle, move |_, window, cx| {
            cx.stop_propagation();
            let _ = weak_middle.update(cx, |ws, cx| close(ws, id, window, cx));
        })
        .on_mouse_down(MouseButton::Right, move |event, _, cx| {
            cx.stop_propagation();
            let _ = weak_menu.update(cx, |ws, cx| {
                state(ws).terminal.menu = Some(Menu::Tab(id, event.position));
                cx.notify();
            });
        })
        .into_any_element()
}

/// The field a tab's name is edited in, in the tab's place.
fn render_name_field(renaming: &Renaming, theme: &Theme) -> AnyElement {
    div()
        .debug_selector(|| "terminal-rename".to_owned())
        .flex_none()
        .w(px(NAME_FIELD_PX))
        .h(px(PILL_HEIGHT_PX))
        .px(px(8.0))
        .flex()
        .items_center()
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .bg(theme.field())
        .border_1()
        .border_color(theme.border_field())
        .text_size(px(fs::PORTAL_TYPE_COMPACT_SIZE))
        .child(div().flex_1().min_w_0().child(renaming.input.clone()))
        .into_any_element()
}

/// Says that the tab in front takes no input, and offers a shell instead.
fn render_read_only(surface: Hsla, theme: &Theme, cx: &Cx<'_>) -> Div {
    let words = div()
        .flex_1()
        .min_w(px(READ_ONLY_TEXT_MIN_PX))
        .child(
            div()
                .font_weight(FontWeight::MEDIUM)
                .child(s::RIGHT_SIDEBAR_TERMINAL_READ_ONLY),
        )
        .child(s::RIGHT_SIDEBAR_TERMINAL_READ_ONLY_HELP);
    div()
        .debug_selector(|| "terminal-read-only".to_owned())
        .flex_none()
        .w_full()
        .px(px(10.0))
        .py(px(8.0))
        .bg(surface)
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(8.0))
        .text_size(px(fs::PORTAL_TYPE_CAPTION_SIZE))
        .text_color(theme.text_secondary())
        .child(words)
        .child(text_button(
            "terminal-open-interactive",
            s::RIGHT_SIDEBAR_TERMINAL_OPEN_INTERACTIVE,
            theme,
            cx,
            new_terminal,
        ))
}

type Run = fn(&mut Ws, u64, &mut Window, &mut Cx<'_>);
/// A menu row's identifier, label, and action.
type Row = (&'static str, &'static str, Run);

fn on_front(
    ws: &mut Ws,
    cx: &mut Cx<'_>,
    f: impl FnOnce(&mut super::Pane, &mut gpui::Context<'_, super::Pane>),
) {
    if let Some(pane) = state(ws).terminal.front().cloned() {
        pane.update(cx, f);
    }
}

fn attach_menu(ws: &Ws, root: Div, theme: &Theme, cx: &Cx<'_>) -> Div {
    let terminal = &ws.browser_pane.tools.terminal;
    let Some(menu) = terminal.menu.as_ref() else {
        return root;
    };
    let (id, position, rows): (u64, _, Vec<Option<Row>>) = match menu {
        Menu::Machines(at) => (0, *at, Vec::new()),
        Menu::Screen(at) => {
            let mut rows: Vec<Option<Row>> = Vec::new();
            let selected = terminal
                .front()
                .is_some_and(|p| !p.read(cx).selected_text().is_empty());
            if selected {
                rows.push(Some(("terminal-copy", s::COMMON_COPY, |ws, _, _, cx| {
                    on_front(ws, cx, |pane, cx| pane.copy_selection(cx));
                })));
            }
            let front = terminal.front();
            if front.is_some_and(|p| p.read(cx).status != Status::ReadOnly) {
                rows.push(Some((
                    "terminal-paste",
                    s::CONTEXT_MENU_EDIT_PASTE,
                    |ws, _, _, cx| {
                        on_front(ws, cx, |pane, cx| pane.paste_clipboard(cx));
                    },
                )));
            }
            if !rows.is_empty() {
                rows.push(None);
            }
            rows.push(Some((
                "terminal-select-all",
                s::CONTEXT_MENU_EDIT_SELECT_ALL,
                |ws, _, _, cx| on_front(ws, cx, |pane, cx| pane.select_all(cx)),
            )));
            (0, *at, rows)
        }
        Menu::Tab(id, at) => {
            let rename: Row = ("terminal-rename-tab", s::FILE_MENU_RENAME, begin_rename);
            let mut rows: Vec<Option<Row>> = vec![Some(rename)];
            rows.push(Some((
                "terminal-close",
                s::COMMON_CLOSE,
                |ws, id, window, cx| close(ws, id, window, cx),
            )));
            if terminal.tabs.len() > 1 {
                rows.push(Some((
                    "terminal-close-others",
                    s::RIGHT_SIDEBAR_TERMINAL_CLOSE_OTHERS,
                    |ws, id, window, cx| close_others(ws, id, window, cx),
                )));
            }
            rows.push(Some((
                "terminal-close-all",
                s::RIGHT_SIDEBAR_TERMINAL_CLOSE_ALL,
                |ws, _, window, cx| close_all(ws, window, cx),
            )));
            rows.push(None);
            rows.push(Some((
                "terminal-hide",
                s::RIGHT_SIDEBAR_TERMINAL_HIDE,
                |ws, _, window, cx| close_tool(ws, Tool::Terminal, window, cx),
            )));
            (*id, *at, rows)
        }
    };
    let mid = match menu {
        Menu::Machines(_) => "terminal-machine-menu",
        Menu::Screen(_) => "terminal-screen-menu",
        Menu::Tab(_, _) => "terminal-tab-menu",
    };
    let weak_out = cx.weak_entity();
    let base = if matches!(menu, Menu::Machines(_)) {
        render_machines(ws, theme, cx)
    } else {
        menu_surface(theme)
    };
    let mut surface = base
        .debug_selector(|| "terminal-menu".to_owned())
        .on_mouse_down_out(move |_, _, cx| {
            let _ = weak_out.update(cx, |ws, cx| {
                state(ws).terminal.menu = None;
                cx.notify();
            });
        });
    for row in rows {
        let Some((key, label, run)) = row else {
            surface = surface.child(menu_separator(theme));
            continue;
        };
        let (weak, weak_nav) = (cx.weak_entity(), cx.weak_entity());
        let key = SharedString::from(key.to_owned());
        let selector = key.to_string();
        let row = menu_row(
            key,
            SharedString::from(label.to_owned()),
            None,
            false,
            theme,
        )
        .debug_selector(move || selector.clone())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            let _ = weak.update(cx, |ws, cx| {
                state(ws).terminal.menu = None;
                run(ws, id, window, cx);
                cx.notify();
            });
        });
        surface = surface.child(menu_nav::item(
            mid,
            label,
            theme.floating_hover(),
            move |window, cx| {
                let _ = weak_nav.update(cx, |ws, cx| {
                    state(ws).terminal.menu = None;
                    run(ws, id, window, cx);
                    cx.notify();
                });
            },
            row,
        ));
    }
    let surface = menu_nav::shell(mid, surface);
    let menu = deferred_anchored_menu(Anchor::TopLeft, position, None, surface, POPOVER);
    root.child(menu.into_any_element())
}
