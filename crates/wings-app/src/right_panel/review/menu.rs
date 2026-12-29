//! Right-click menu of a changed file.

use gpui::{
    Anchor, Div, InteractiveElement, IntoElement, ParentElement, Pixels, Point, SharedString,
    Stateful, StatefulInteractiveElement, Styled, Window, div,
};
use wings_i18n::generated::strings as s;
use wings_ui::Theme;
use wings_ui::menu::{
    deferred_anchored_menu, menu_row, menu_row_base, menu_separator, menu_surface,
};
use wings_ui::menu_nav;
use wings_ui::z_order::POPOVER;

use super::super::{Cx, Tool, Ws, files, is_local, open as open_tool, state};
use super::api::Change;
use super::{ask_revert, entry, open_file, select, toggle_staged};

/// The open menu.
pub(super) struct Menu {
    change: Change,
    position: Point<Pixels>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Item {
    OpenChanges,
    OpenFile,
    ToggleStaged,
    Revert,
    ShowInTree,
    Reveal,
    CopyPath,
    CopyRelativePath,
    Download,
}

impl Item {
    fn view(self, staged: bool) -> (&'static str, &'static str) {
        match self {
            Self::OpenChanges => ("review-menu-changes", s::STATUS_STACK_CODING_OPEN_CHANGES),
            Self::OpenFile => ("review-menu-file", s::STATUS_STACK_CODING_OPEN_FILE),
            Self::ToggleStaged if staged => ("review-menu-stage", s::STATUS_STACK_CODING_UNSTAGE),
            Self::ToggleStaged => ("review-menu-stage", s::STATUS_STACK_CODING_STAGE),
            Self::Revert => ("review-menu-revert", s::STATUS_STACK_CODING_REVERT),
            Self::ShowInTree => ("review-menu-tree", s::FILE_MENU_REVEAL_IN_SIDEBAR),
            Self::Reveal => ("review-menu-reveal", files::reveal_label()),
            Self::CopyPath => ("review-menu-copy", s::FILE_MENU_COPY_PATH),
            Self::CopyRelativePath => {
                ("review-menu-copy-relative", s::FILE_MENU_COPY_RELATIVE_PATH)
            }
            Self::Download => ("review-menu-download", s::FILE_MENU_DOWNLOAD),
        }
    }
}

/// Groups of rows; changes to the repository only where the listed changes are uncommitted.
pub(super) fn items(local: bool, editable: bool) -> Vec<Vec<Item>> {
    let mut groups = vec![vec![Item::OpenChanges, Item::OpenFile]];
    if editable {
        groups.push(vec![Item::ToggleStaged, Item::Revert]);
    }
    let mut places = vec![Item::ShowInTree];
    if local {
        places.push(Item::Reveal);
    }
    groups.push(places);
    groups.push(vec![Item::CopyPath, Item::CopyRelativePath]);
    if !local {
        groups.push(vec![Item::Download]);
    }
    groups
}

pub(super) fn open(ws: &mut Ws, change: Change, position: Point<Pixels>, cx: &mut Cx<'_>) {
    state(ws).review.menu = Some(Menu { change, position });
    cx.notify();
}

fn run(ws: &mut Ws, item: Item, window: &mut Window, cx: &mut Cx<'_>) {
    cx.notify();
    let Some(menu) = state(ws).review.menu.take() else {
        return;
    };
    let change = menu.change;
    let Some(entry) = entry(ws, &change) else {
        return;
    };
    match item {
        Item::OpenChanges => select(ws, change, cx),
        Item::OpenFile => open_file(ws, &change, window, cx),
        Item::ToggleStaged => toggle_staged(ws, &change, cx),
        Item::Revert => ask_revert(ws, Some(change.path), window, cx),
        Item::ShowInTree => {
            open_tool(ws, Tool::Files, window, cx);
            files::show_in_tree(ws, &entry.path, cx);
        }
        Item::Reveal => files::reveal(ws, &entry, cx),
        Item::CopyPath => files::copy_text(ws, entry.path, cx),
        Item::CopyRelativePath => files::copy_text(ws, change.path, cx),
        Item::Download => files::download(ws, &entry, window, cx),
    }
}

pub(super) fn build_row(item: Item, staged: bool, theme: &Theme) -> Stateful<Div> {
    let (id, label) = item.view(staged);
    if item == Item::Revert {
        let hover = theme.danger_hover();
        return menu_row_base(theme)
            .id(id)
            .cursor_pointer()
            .text_color(theme.text_danger())
            .hover(move |st| st.bg(hover))
            .child(
                div()
                    .min_w_0()
                    .flex_shrink(1.0)
                    .child(SharedString::new_static(label)),
            );
    }
    menu_row(id, SharedString::new_static(label), None, false, theme)
}

pub(super) fn attach_menu(ws: &Ws, root: Div, theme: &Theme, cx: &Cx<'_>) -> Div {
    let panel = &ws.browser_pane.tools;
    let Some(menu) = panel.review.menu.as_ref() else {
        return root;
    };
    let weak_out = cx.weak_entity();
    let mut surface = menu_surface(theme)
        .debug_selector(|| "review-menu".to_owned())
        .on_mouse_down_out(move |_, _, cx| {
            let _ = weak_out.update(cx, |ws, cx| {
                state(ws).review.menu = None;
                cx.notify();
            });
        });
    let serial = panel.review.serial;
    let editable = panel.editable();
    for (i, group) in items(is_local(ws), editable).into_iter().enumerate() {
        if i > 0 {
            surface = surface.child(menu_separator(theme));
        }
        for item in group {
            let (id, label) = item.view(menu.change.staged);
            let hover = if item == Item::Revert {
                theme.danger_hover()
            } else {
                theme.floating_hover()
            };
            let (weak, weak_nav) = (cx.weak_entity(), cx.weak_entity());
            let row = build_row(item, menu.change.staged, theme)
                .debug_selector(move || id.to_owned())
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    let _ = weak.update(cx, |ws, cx| {
                        if super::current(ws, serial, cx) {
                            run(ws, item, window, cx)
                        }
                    });
                });
            surface = surface.child(menu_nav::item(
                "review-menu",
                label,
                hover,
                move |window, cx| {
                    let _ = weak_nav.update(cx, |ws, cx| {
                        if super::current(ws, serial, cx) {
                            run(ws, item, window, cx)
                        }
                    });
                },
                row,
            ));
        }
    }
    let surface = menu_nav::shell("review-menu", surface);
    let menu = deferred_anchored_menu(Anchor::TopLeft, menu.position, None, surface, POPOVER);
    root.child(menu.into_any_element())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menukeys_p25_revert_row_uses_destructive_color() {
        for theme in [Theme::dark(), Theme::light()] {
            let mut rev = build_row(Item::Revert, false, &theme);
            assert_eq!(rev.style().text.color, Some(theme.text_danger()));
            let mut stg = build_row(Item::ToggleStaged, false, &theme);
            assert_eq!(stg.style().text.color, Some(theme.text_primary()));
            let mut open = build_row(Item::OpenChanges, true, &theme);
            assert_eq!(open.style().text.color, Some(theme.text_primary()));
        }
    }
}
