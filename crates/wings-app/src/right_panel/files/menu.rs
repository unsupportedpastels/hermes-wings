//! Right-click menu of a file or folder.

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

use super::super::confirm::{self, Action};
use super::super::{Cx, Ws, is_local, state};
use super::api::Entry;
use super::{attach, begin_rename, copy_path, download, reveal};

/// The open menu.
pub(super) struct Menu {
    pub(super) entry: Entry,
    position: Point<Pixels>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Item {
    Reveal,
    Attach,
    CopyPath,
    CopyRelativePath,
    Download,
    Rename,
    Delete,
}

/// The system file manager's name for revealing a file.
pub(crate) const fn reveal_label() -> &'static str {
    if cfg!(target_os = "macos") {
        s::FILE_MENU_REVEAL_FINDER
    } else if cfg!(target_os = "windows") {
        s::FILE_MENU_REVEAL_EXPLORER
    } else {
        s::FILE_MENU_REVEAL_FILE_MANAGER
    }
}

impl Item {
    const fn view(self) -> (&'static str, &'static str) {
        match self {
            Self::Reveal => ("file-menu-reveal", reveal_label()),
            Self::Attach => ("file-menu-attach", s::RIGHT_SIDEBAR_ADD_TO_CHAT),
            Self::CopyPath => ("file-menu-copy-path", s::FILE_MENU_COPY_PATH),
            Self::CopyRelativePath => ("file-menu-copy-relative", s::FILE_MENU_COPY_RELATIVE_PATH),
            Self::Download => ("file-menu-download", s::FILE_MENU_DOWNLOAD),
            Self::Rename => ("file-menu-rename", s::FILE_MENU_RENAME),
            Self::Delete => ("file-menu-delete", s::FILE_MENU_DELETE),
        }
    }
}

/// Groups of rows offered for `entry`: disk actions only when the disk is this computer's.
pub(super) fn items(entry: &Entry, local: bool, can_rename: bool) -> Vec<Vec<Item>> {
    let mut groups = Vec::new();
    if local {
        groups.push(vec![Item::Reveal]);
    }
    groups.push(vec![Item::Attach, Item::CopyPath, Item::CopyRelativePath]);
    if !local && !entry.is_dir {
        groups.push(vec![Item::Download]);
    }
    let mut edits = Vec::new();
    if can_rename {
        edits.push(Item::Rename);
    }
    if local {
        edits.push(Item::Delete);
    }
    if !edits.is_empty() {
        groups.push(edits);
    }
    groups
}

pub(super) fn open(ws: &mut Ws, entry: Entry, position: Point<Pixels>, cx: &mut Cx<'_>) {
    let files = &mut state(ws).files;
    files.selected = Some(entry.path.clone());
    files.menu = Some(Menu { entry, position });
    cx.notify();
}

pub(super) fn run(ws: &mut Ws, item: Item, window: &mut Window, cx: &mut Cx<'_>) {
    cx.notify();
    let Some(menu) = state(ws).files.menu.take() else {
        return;
    };
    let entry = menu.entry;
    match item {
        Item::Reveal => reveal(ws, &entry, cx),
        Item::Attach => attach(ws, &entry, window, cx),
        Item::CopyPath => copy_path(ws, &entry, false, cx),
        Item::CopyRelativePath => copy_path(ws, &entry, true, cx),
        Item::Download => download(ws, &entry, window, cx),
        Item::Rename => begin_rename(ws, entry, window, cx),
        Item::Delete => confirm::ask(ws, Action::TrashFile(entry), window, cx),
    }
}

pub(super) fn build_row(item: Item, theme: &Theme) -> Stateful<Div> {
    let (id, label) = item.view();
    if item == Item::Delete {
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
    let files = &ws.browser_pane.tools.files;
    let Some(menu) = files.menu.as_ref() else {
        return root;
    };
    let weak_out = cx.weak_entity();
    let mut surface = menu_surface(theme)
        .debug_selector(|| "file-menu".to_owned())
        .on_mouse_down_out(move |_, _, cx| {
            let _ = weak_out.update(cx, |ws, cx| {
                state(ws).files.menu = None;
                cx.notify();
            });
        });
    let groups = items(&menu.entry, is_local(ws), files.can_rename);
    for (i, group) in groups.into_iter().enumerate() {
        if i > 0 {
            surface = surface.child(menu_separator(theme));
        }
        for item in group {
            let (id, label) = item.view();
            let hover = if item == Item::Delete {
                theme.danger_hover()
            } else {
                theme.floating_hover()
            };
            let (weak, weak_nav) = (cx.weak_entity(), cx.weak_entity());
            let row = build_row(item, theme)
                .debug_selector(move || id.to_owned())
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    let _ = weak.update(cx, |ws, cx| run(ws, item, window, cx));
                });
            surface = surface.child(menu_nav::item(
                "file-menu",
                label,
                hover,
                move |window, cx| {
                    let _ = weak_nav.update(cx, |ws, cx| run(ws, item, window, cx));
                },
                row,
            ));
        }
    }
    let surface = menu_nav::shell("file-menu", surface);
    let menu = deferred_anchored_menu(Anchor::TopLeft, menu.position, None, surface, POPOVER);
    root.child(menu.into_any_element())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menukeys_p25_delete_row_uses_destructive_color() {
        for theme in [Theme::dark(), Theme::light()] {
            let mut del = build_row(Item::Delete, &theme);
            assert_eq!(del.style().text.color, Some(theme.text_danger()));
            let mut ren = build_row(Item::Rename, &theme);
            assert_eq!(ren.style().text.color, Some(theme.text_primary()));
        }
    }
}
