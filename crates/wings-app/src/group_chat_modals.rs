//! The group chat dialogs on the window: their keys, their dismissal and where they are drawn.

use gpui::{Context, Div, KeyDownEvent, ParentElement, Window};
use wings_ui::Theme;

use super::{
    close_create_dialog, close_disband_dialog, render_create_group_dialog,
    render_disband_group_dialog, room_view, submit_create, submit_disband,
};
use crate::delete_modal::render_delete_modal;
use crate::globals::deep_link::modal::render_deep_link_modal;
use crate::rename_modal::render_rename_modal;
use crate::workspace::WingsWorkspace;

/// Whether a modal owned by the active group chat room is open.
pub(crate) fn has_room_modal(ws: &WingsWorkspace) -> bool {
    room_view::settings::is_open(ws) || room_view::peer_rows::asking(ws)
}

/// Whether the active group chat room's header menu is open.
pub(crate) fn has_room_menu(ws: &WingsWorkspace) -> bool {
    ws.group_chats
        .active_room
        .as_ref()
        .is_some_and(|r| r.menu_at.is_some())
}

/// Whether the active group chat room's selection context menu is open.
pub(crate) fn has_room_selection_menu(ws: &WingsWorkspace) -> bool {
    ws.group_chats
        .active_room
        .as_ref()
        .is_some_and(|r| r.selection.has_context_menu())
}

/// Closes the active group chat room's selection context menu if open.
pub(crate) fn dismiss_room_selection_menu(ws: &mut WingsWorkspace) -> bool {
    ws.group_chats
        .active_room
        .as_ref()
        .is_some_and(|r| r.selection.dismiss_context_menu())
}

/// Closes the active group chat room's header menu if open.
pub(crate) fn dismiss_room_menu(ws: &mut WingsWorkspace) -> bool {
    ws.group_chats
        .active_room
        .as_mut()
        .is_some_and(|r| r.menu_at.take().is_some())
}

/// Intercepts `Escape`/`Enter` and shields global shortcuts while a group chat modal is open.
pub(crate) fn handle_key_down(
    ws: &mut WingsWorkspace,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    if ws.rename.is_some() || ws.delete.is_some() {
        return ws.handle_key_down(event, window, cx);
    }
    let m = event.keystroke.modifiers;
    let plain = !m.platform && !m.control && !m.alt && !m.shift && !m.function;
    let shortcut =
        m.platform || m.control || m.function || (m.alt && event.keystroke.key_char.is_none());
    let key = event.keystroke.key.as_str();
    if ws.group_chats.create.is_some() {
        if plain && key == "escape" {
            close_create_dialog(ws, Some(window), cx);
            cx.stop_propagation();
        } else if plain && key == "enter" {
            let _ = submit_create(ws, cx);
            cx.stop_propagation();
        } else if shortcut {
            cx.stop_propagation();
        }
        return;
    }
    if ws.group_chats.disband.is_some() {
        if plain && key == "escape" {
            close_disband_dialog(ws, false, Some(window), cx);
        } else if plain && key == "enter" {
            let _ = submit_disband(ws, cx);
        }
        cx.stop_propagation();
        return;
    }
    if room_view::settings::is_open(ws) {
        if plain && key == "escape" {
            room_view::settings::close(ws, Some(window), cx);
            cx.stop_propagation();
        } else if shortcut {
            cx.stop_propagation();
        }
        return;
    }
    if room_view::peer_rows::asking(ws) {
        if plain && key == "escape" {
            room_view::peer_rows::stop_asking(ws, Some(window), cx);
        }
        cx.stop_propagation();
        return;
    }
    if ws.group_chats.room_rename.is_some()
        && !ws.image_lightbox.is_open()
        && plain
        && key == "escape"
    {
        room_view::cancel_room_rename(ws, Some(window), cx);
        cx.stop_propagation();
        return;
    }
    ws.handle_key_down(event, window, cx);
}

/// Closes an open group chat modal first on `Escape`, otherwise falls back to transient overlays.
pub(crate) fn dismiss_or_transient(
    ws: &mut WingsWorkspace,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    if ws.group_chats.create.is_some() {
        close_create_dialog(ws, None, cx);
        return true;
    }
    if ws.group_chats.disband.is_some() {
        close_disband_dialog(ws, false, None, cx);
        return true;
    }
    if room_view::settings::is_open(ws) {
        room_view::settings::close(ws, None, cx);
        return true;
    }
    if room_view::peer_rows::asking(ws) {
        room_view::peer_rows::stop_asking(ws, None, cx);
        return true;
    }
    let room = ws.group_chats.active_room.as_mut();
    if room.is_some_and(|r| r.menu_at.take().is_some()) || dismiss_room_selection_menu(ws) {
        cx.notify();
        return true;
    }
    if ws.group_chats.room_rename.is_some() && !ws.image_lightbox.is_open() {
        room_view::cancel_room_rename(ws, None, cx);
        return true;
    }
    ws.dismiss_transient_overlays(cx)
}

/// Mounts active root modals (`rename`, `delete`, group chat dialogs, and `deep_link_confirm`).
pub(crate) fn attach_all_modals(
    ws: &WingsWorkspace,
    mut root: Div,
    theme: &Theme,
    cx: &Context<WingsWorkspace>,
) -> Div {
    if let Some(rename) = ws.rename.as_ref() {
        root = root.children(render_rename_modal(ws, rename, &ws.rename_input, theme, cx));
    }
    let delete = ws.delete.iter();
    root = root.children(delete.flat_map(|open| render_delete_modal(open, theme, cx)));
    root = crate::content_cards_glue::attach(ws, root, theme, cx);
    root = crate::status_card::attach(ws, root, theme, cx);
    if ws.rename.is_none() && ws.delete.is_none() {
        let gc = &ws.group_chats;
        if let Some(create) = gc.create.as_ref() {
            root = root.children(render_create_group_dialog(
                create,
                &gc.search_input,
                &gc.name_input,
                &gc.focus_handle,
                theme,
                cx,
            ));
        } else if let Some(disband) = gc.disband.as_ref() {
            root = root.children(render_disband_group_dialog(
                disband,
                &gc.focus_handle,
                theme,
                cx,
            ));
        } else if let Some(open) = room_view::settings::render(ws, theme, cx) {
            root = root.children(open);
        } else if let Some(open) = room_view::peer_rows::question(ws, theme, cx) {
            root = root.children(open);
        } else if let Some(confirm) = ws.deep_link_confirm.as_ref() {
            root = root.children(render_deep_link_modal(confirm, theme, cx));
        }
    }
    let root = crate::approval_glue::attach(ws, root, theme, cx);
    crate::open_failed::attach(ws, root, theme, cx)
}
