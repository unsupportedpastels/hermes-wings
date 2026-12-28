//! Files tool layout: title, actions, search field, and the tree.

use gpui::{
    AnyElement, ClickEvent, Div, InteractiveElement, IntoElement, MouseButton, ParentElement, Role,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder,
    uniform_list,
};
use wings_i18n::generated::strings as s;
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size as fs, line_height_px as lh, radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::{icon, spinner};
use wings_ui::scale::px;

use super::super::view::{action_button, render_header, render_notice, short_path, text_button};
use super::super::{Cx, Ws, state};
use super::api::{ChangeKind, display_text, relative_to};
use super::tree::Row;
use super::{
    activate, attach, collapse_all, drag, export, keys, menu, preview, refresh, toggle_ignored,
};

const ROW_HEIGHT_PX: f32 = 28.0;
const INDENT_PX: f32 = 10.0;
const ROW_INSET_PX: f32 = 17.0;

pub(crate) fn render(ws: &Ws, theme: &Theme, cx: &Cx<'_>) -> Div {
    let files = &ws.browser_pane.tools.files;
    let weak = cx.weak_entity();
    let mut pane = div()
        .debug_selector(|| "files-pane".to_owned())
        .size_full()
        .min_h_0()
        .flex()
        .flex_col()
        .on_key_down(move |event, window, cx| {
            let _ = weak.update(cx, |ws, cx| {
                if !super::super::confirm::handle_key(ws, event, cx) {
                    keys::handle(ws, event, window, cx);
                }
            });
        });
    if let Some(focus) = ws.browser_pane.tools.focus.as_ref() {
        pane = pane.track_focus(focus);
    }
    // An attached file can be looked at in a chat without a folder too.
    if let Some(shown) = files.preview.as_ref() {
        let pane = pane.child(preview::render(ws, shown, theme, cx));
        return export::attach_menu(ws, pane, theme, cx);
    }
    if files.root.is_empty() {
        let open = text_button(
            "files-open-folder",
            s::RIGHT_SIDEBAR_OPEN_FOLDER,
            theme,
            cx,
            crate::workspace_keys_extra::open_folder_as_project,
        );
        return pane.child(render_notice(
            s::RIGHT_SIDEBAR_NO_PROJECT_OPEN,
            Some(s::RIGHT_SIDEBAR_NO_PROJECT_BODY.into()),
            Some(open),
            theme,
        ));
    }
    let pane = pane
        .child(render_title(ws, theme, cx))
        .children(render_search(ws, theme))
        .child(render_body(ws, theme, cx));
    menu::attach_menu(ws, pane, theme, cx)
}

fn render_title(ws: &Ws, theme: &Theme, cx: &Cx<'_>) -> Div {
    let files = &ws.browser_pane.tools.files;
    let root = files.root.trim_end_matches(['/', '\\']);
    let name = root.rsplit(['/', '\\']).next().unwrap_or(root);
    let name = if name.is_empty() { &files.root } else { name };
    let (eye, eye_label) = if files.show_ignored {
        (Icon::Eye, s::RIGHT_SIDEBAR_HIDE_IGNORED)
    } else {
        (Icon::EyeOff, s::RIGHT_SIDEBAR_SHOW_IGNORED)
    };
    let mut actions = vec![
        action_button(
            "files-search",
            Icon::Search,
            s::REDESIGN_LIBRARY_SEARCH_FILE,
            files.search.is_some(),
            theme,
            cx,
            super::toggle_search,
        ),
        action_button(
            "files-show-ignored",
            eye,
            eye_label,
            files.show_ignored,
            theme,
            cx,
            |ws, _, cx| toggle_ignored(ws, cx),
        ),
        action_button(
            "files-refresh",
            Icon::UpdatesSync,
            s::RIGHT_SIDEBAR_REFRESH_TREE,
            false,
            theme,
            cx,
            |ws, _, cx| refresh(ws, cx),
        ),
    ];
    if !files.open.is_empty() {
        actions.push(action_button(
            "files-collapse",
            Icon::Menu,
            s::RIGHT_SIDEBAR_COLLAPSE_ALL,
            false,
            theme,
            cx,
            |ws, _, cx| collapse_all(ws, cx),
        ));
    }
    let width = ws.browser_pane.tools.width() - 150.0;
    render_header(
        display_text(name, 200),
        Some(short_path(&files.root, width)),
        actions,
        theme,
    )
}

fn render_search(ws: &Ws, theme: &Theme) -> Option<Div> {
    let search = ws.browser_pane.tools.files.search.as_ref()?;
    Some(
        div()
            .debug_selector(|| "files-search-field".to_owned())
            .flex_none()
            .mx(px(20.0))
            .mb(px(8.0))
            .h(px(30.0))
            .px(px(8.0))
            .flex()
            .items_center()
            .gap(px(6.0))
            .rounded(px(radius::PORTAL_RADIUS_CONTROL))
            .bg(theme.field())
            .border_1()
            .border_color(theme.border_field())
            .child(icon(Icon::Search, 12.0, theme.text_tertiary()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .child(search.input.clone()),
            ),
    )
}

fn render_body(ws: &Ws, theme: &Theme, cx: &Cx<'_>) -> AnyElement {
    let files = &ws.browser_pane.tools.files;
    let searching = files.search.as_ref().filter(|q| !q.query.is_empty());
    let notice = |title, body, action| render_notice(title, body, action, theme);
    if let Some(search) = searching {
        match search.hits.as_deref() {
            None => return notice(s::RIGHT_SIDEBAR_LOADING_FILES, None, None).into_any_element(),
            Some([]) => return notice(s::CATALOG_NO_RESULTS, None, None).into_any_element(),
            Some(_) => {}
        }
    } else {
        match files.listings.get(&files.root) {
            None => {
                return notice(s::RIGHT_SIDEBAR_LOADING_TREE, None, None).into_any_element();
            }
            Some(Err(e)) => {
                let retry = text_button(
                    "files-retry",
                    s::RIGHT_SIDEBAR_TRY_AGAIN,
                    theme,
                    cx,
                    |ws, _, cx| refresh(ws, cx),
                );
                let body: SharedString = display_text(e, 300).into();
                let title = s::RIGHT_SIDEBAR_UNREADABLE_TITLE;
                return notice(title, Some(body), Some(retry)).into_any_element();
            }
            Some(Ok(rows)) if rows.is_empty() => {
                let body = s::RIGHT_SIDEBAR_EMPTY_BODY.into();
                return notice(s::RIGHT_SIDEBAR_EMPTY_TITLE, Some(body), None).into_any_element();
            }
            Some(Ok(_)) => {}
        }
    }
    let rows = files.visible_rows();
    let (count, by_path) = (rows.len(), searching.is_some());
    let theme = *theme;
    let list = cx.processor(move |ws: &mut Ws, range: std::ops::Range<usize>, _, cx| {
        range
            .filter_map(|i| rows.get(i))
            .map(|row| render_row(ws, row, by_path, &theme, cx))
            .collect::<Vec<_>>()
    });
    div()
        .id("files-tree-region")
        .role(Role::Tree)
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .flex_col()
        .child(
            uniform_list("files-tree", count, list)
                .track_scroll(&files.scroll)
                .debug_selector(|| "files-tree".to_owned())
                .flex_1()
                .min_h_0()
                .w_full(),
        )
        .into_any_element()
}

fn render_row(ws: &Ws, row: &Row, by_path: bool, theme: &Theme, cx: &Cx<'_>) -> AnyElement {
    let files = &ws.browser_pane.tools.files;
    let path = row.entry.path.as_str();
    let selected = files.selected.as_deref() == Some(path);
    let ink = match files.changes.get(path) {
        Some(ChangeKind::Added) => theme.status_success(),
        Some(ChangeKind::Modified) => theme.status_warning(),
        Some(ChangeKind::Conflicted) => theme.status_danger(),
        None if selected => theme.text_primary(),
        None => theme.text_secondary(),
    };
    let glyph = if row.loading {
        spinner(12.0, theme.text_tertiary()).into_any_element()
    } else {
        let kind = match (row.failed, row.entry.is_dir) {
            (true, _) => Icon::Warning,
            (false, true) => Icon::Folder,
            (false, false) => Icon::Files,
        };
        let tint = if row.open {
            theme.text_primary()
        } else {
            theme.text_tertiary()
        };
        icon(kind, 14.0, tint).into_any_element()
    };
    let renaming = files.renaming.as_ref().filter(|r| r.entry.path == path);
    let label = if by_path {
        display_text(&relative_to(&files.root, path).unwrap_or_default(), 1_024)
    } else {
        row.entry.label()
    };
    let aria_label = SharedString::from(label.clone());
    let name = match renaming {
        Some(renaming) => div()
            .debug_selector(|| "file-rename".to_owned())
            .flex_1()
            .min_w_0()
            .px(px(4.0))
            .rounded(px(radius::PORTAL_RADIUS_CONTROL))
            .bg(theme.field())
            .border_1()
            .border_color(theme.border_field())
            .child(renaming.input.clone()),
        None => div().flex_1().min_w_0().truncate().child(label),
    };
    let (click, right) = (row.entry.clone(), row.entry.clone());
    let (weak, weak_menu) = (cx.weak_entity(), cx.weak_entity());
    let editing = renaming.is_some();
    let hover = theme.row_hover();
    let selector = format!("file-row-{}", row.entry.name);
    let row = div()
        .id(SharedString::from(path.to_owned()))
        .debug_selector(move || selector.clone())
        .role(Role::TreeItem)
        .aria_label(aria_label)
        .aria_selected(selected)
        .when(row.entry.is_dir, |el| el.aria_expanded(row.open))
        .h(px(ROW_HEIGHT_PX))
        .w_full()
        .pl(px(ROW_INSET_PX + INDENT_PX * row.depth as f32 - 7.0))
        .pr(px(10.0))
        .flex()
        .items_center()
        .gap(px(spacing::PORTAL_SPACE_TIGHT))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .text_size(px(fs::PORTAL_TYPE_UI_SIZE))
        .line_height(px(lh::PORTAL_SIDEBAR_ROW_LINE))
        .text_color(ink)
        .cursor_pointer()
        .when(selected, |el| el.bg(theme.selected()))
        .when(!selected, |el| el.hover(move |st| st.bg(hover)))
        .child(
            div()
                .flex_none()
                .w(px(14.0))
                .flex()
                .items_center()
                .child(glyph),
        )
        .child(name)
        .when(!editing, |el| {
            drag::source(el, &row.entry, &files.root, theme)
                .on_click(move |event: &ClickEvent, window: &mut Window, cx| {
                    cx.stop_propagation();
                    let _ = weak.update(cx, |ws, cx| {
                        // Read renaming live so a click before re-render cannot yank focus or preview.
                        if state(ws)
                            .files
                            .renaming
                            .as_ref()
                            .is_some_and(|r| r.entry.path == click.path)
                        {
                            return;
                        }
                        if event.modifiers().shift {
                            return attach(ws, &click, window, cx);
                        }
                        if let Some(focus) = state(ws).focus.clone() {
                            window.focus(&focus, cx);
                        }
                        if click.is_dir || event.click_count() == 2 {
                            activate(ws, &click, cx);
                        } else {
                            state(ws).files.selected = Some(click.path.clone());
                            cx.notify();
                        }
                    });
                })
                .on_mouse_down(MouseButton::Right, move |event, _, cx| {
                    cx.stop_propagation();
                    let _ = weak_menu.update(cx, |ws, cx| {
                        menu::open(ws, right.clone(), event.position, cx);
                    });
                })
        });
    // The list gives each item its width, so the gutter goes around the row.
    div().w_full().px(px(10.0)).child(row).into_any_element()
}
