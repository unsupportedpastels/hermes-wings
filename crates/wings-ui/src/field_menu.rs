//! Shared right-click edit context menu for text fields outside the main composer
//! (`apps/desktop/src/app/context-menu/app-context-menu.tsx`).
//!
//! Renders at [`z_order::FIELD_MENU`] with strict viewport clamping so it stays above
//! dialogs, the command palette, and the first-run setup overlay, and registers its
//! rows with [`crate::menu_nav`] for keyboard navigation.

use std::collections::HashMap;
use std::rc::Rc;

use gpui::accesskit::Role;
use gpui::{
    Anchor, App, BorrowAppContext, Deferred, Div, FocusHandle, Global, InteractiveElement,
    KeyDownEvent, MouseButton, ParentElement, Pixels, Point, SharedString,
    StatefulInteractiveElement, Styled, Window, WindowId, div,
};
use wings_i18n::generated::strings;
use wings_tokens::generated::font_size;

use crate::menu::{
    MENU_MIN_WIDTH, deferred_anchored_menu, menu_row, menu_row_base, menu_separator, menu_surface,
};
use crate::scale::px;
use crate::{Theme, menu_nav, z_order};

/// Debug selector and [`menu_nav`] identifier for the shared field context menu.
pub const FIELD_MENU_ID: &str = "field-context-menu";

/// Edit verb offered by the shared text-field context menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldEditCommand {
    Cut,
    Copy,
    Paste,
    SelectAll,
}

/// Snapshot of a text field captured when its context menu opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FieldMenuState {
    pub position: Point<Pixels>,
    pub has_selection: bool,
    pub has_text: bool,
    pub masked: bool,
}

/// Returns the platform accelerator label shown beside `cmd` (Desktop `EDIT_SHORTCUTS`).
pub const fn shortcut_label_for(cmd: FieldEditCommand, is_macos: bool) -> &'static str {
    match (cmd, is_macos) {
        (FieldEditCommand::Cut, true) => "\u{2318}X",
        (FieldEditCommand::Copy, true) => "\u{2318}C",
        (FieldEditCommand::Paste, true) => "\u{2318}V",
        (FieldEditCommand::SelectAll, true) => "\u{2318}A",
        (FieldEditCommand::Cut, false) => "Ctrl+X",
        (FieldEditCommand::Copy, false) => "Ctrl+C",
        (FieldEditCommand::Paste, false) => "Ctrl+V",
        (FieldEditCommand::SelectAll, false) => "Ctrl+A",
    }
}

type AliveCheck = Rc<dyn Fn(&App) -> bool>;
type CommandHandler = Rc<dyn Fn(FieldEditCommand, &mut Window, &mut App)>;
type Activate = Rc<dyn Fn(&mut Window, &mut App)>;

struct OpenFieldMenu {
    seq: u64,
    state: FieldMenuState,
    focus: FocusHandle,
    is_alive: AliveCheck,
    on_command: CommandHandler,
}

#[derive(Default)]
struct FieldMenuRegistry {
    next_seq: u64,
    menus: HashMap<WindowId, OpenFieldMenu>,
    claimed: HashMap<WindowId, (u64, Point<Pixels>)>,
}

impl Global for FieldMenuRegistry {}

fn win_id(window: &Window) -> WindowId {
    window.window_handle().window_id()
}

fn ensure_registry(cx: &mut App) {
    if !cx.has_global::<FieldMenuRegistry>() {
        cx.set_global(FieldMenuRegistry::default());
        cx.on_window_closed(|cx, id| {
            if cx.has_global::<FieldMenuRegistry>() {
                cx.update_global::<FieldMenuRegistry, _>(|reg, _| {
                    reg.menus.remove(&id);
                    reg.claimed.remove(&id);
                });
            }
        })
        .detach();
    }
}

fn next_seq(reg: &mut FieldMenuRegistry) -> u64 {
    reg.next_seq = reg.next_seq.wrapping_add(1).max(1);
    reg.next_seq
}

/// Marks a right-click at `position` as owned by an enclosing surface (such as the main
/// composer) so a child field lets the press bubble without opening the generic menu.
pub fn claim_right_click(position: Point<Pixels>, window: &mut Window, cx: &mut App) {
    let id = win_id(window);
    ensure_registry(cx);
    let seq = cx.update_default_global::<FieldMenuRegistry, _>(|reg, _| {
        let seq = next_seq(reg);
        reg.claimed.insert(id, (seq, position));
        seq
    });
    window.defer(cx, move |window, cx| {
        if let Some(reg) = cx.try_global::<FieldMenuRegistry>()
            && reg.claimed.get(&win_id(window)).map(|(s, _)| *s) != Some(seq)
        {
            return;
        }
        cx.update_default_global::<FieldMenuRegistry, _>(|reg, _| {
            if reg.claimed.get(&id).map(|(s, _)| *s) == Some(seq) {
                reg.claimed.remove(&id);
            }
        });
    });
}

/// Consumes a matching [`claim_right_click`] for `position`, returning `true` if claimed.
pub fn take_claimed_right_click(position: Point<Pixels>, window: &Window, cx: &mut App) -> bool {
    let id = win_id(window);
    let matches = cx
        .try_global::<FieldMenuRegistry>()
        .and_then(|reg| reg.claimed.get(&id))
        .is_some_and(|(_, pos)| *pos == position);
    if !matches {
        return false;
    }
    cx.update_default_global::<FieldMenuRegistry, _>(|reg, _| {
        reg.claimed.remove(&id);
    });
    true
}

/// Opens (or replaces) the field context menu for `window`.
pub fn open(
    state: FieldMenuState,
    focus: FocusHandle,
    is_alive: impl Fn(&App) -> bool + 'static,
    on_command: impl Fn(FieldEditCommand, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let id = win_id(window);
    ensure_registry(cx);
    cx.update_default_global::<FieldMenuRegistry, _>(|reg, _| {
        let seq = next_seq(reg);
        reg.menus.insert(
            id,
            OpenFieldMenu {
                seq,
                state,
                focus,
                is_alive: Rc::new(is_alive),
                on_command: Rc::new(on_command),
            },
        );
    });
    window.refresh();
}

/// Returns `true` when a live field context menu is currently open in `window`.
pub fn is_open(window: &Window, cx: &App) -> bool {
    cx.try_global::<FieldMenuRegistry>()
        .and_then(|reg| reg.menus.get(&win_id(window)))
        .is_some_and(|entry| (entry.is_alive)(cx))
}

/// Closes any open field context menu in `window`, returning `true` if a live one was open.
/// Stale entries whose field has already been dropped are removed without claiming the event.
pub fn dismiss(window: &mut Window, cx: &mut App) -> bool {
    let id = win_id(window);
    let had = cx
        .try_global::<FieldMenuRegistry>()
        .is_some_and(|reg| reg.menus.contains_key(&id));
    if !had {
        return false;
    }
    let is_alive = cx.update_default_global::<FieldMenuRegistry, _>(|reg, _| {
        reg.menus.remove(&id).map(|e| e.is_alive)
    });
    let alive = is_alive.is_some_and(|check| check(cx));
    if alive {
        window.refresh();
    }
    alive
}

fn dismiss_if_seq(window: &mut Window, seq: u64, cx: &mut App) -> bool {
    let id = win_id(window);
    let matches = cx
        .try_global::<FieldMenuRegistry>()
        .and_then(|reg| reg.menus.get(&id))
        .is_some_and(|entry| entry.seq == seq);
    if !matches {
        return false;
    }
    let removed = cx.update_default_global::<FieldMenuRegistry, _>(|reg, _| {
        if reg.menus.get(&id).is_some_and(|entry| entry.seq == seq) {
            reg.menus.remove(&id);
            true
        } else {
            false
        }
    });
    if removed {
        window.refresh();
    }
    removed
}

/// Handles a capture-phase key press while a field context menu is open in `window`.
///
/// `Escape` closes the menu and restores focus to its field without closing any dialog
/// behind it; navigation and unmodified keys route through [`menu_nav`] and are consumed
/// so they never leak into the field.
pub fn handle_key(event: &KeyDownEvent, window: &mut Window, cx: &mut App) -> bool {
    if !is_open(window, cx) {
        return false;
    }
    let ks = &event.keystroke;
    let m = ks.modifiers;
    if ks.key == "escape" && !m.modified() {
        let id = win_id(window);
        let target = cx.update_default_global::<FieldMenuRegistry, _>(|reg, _| {
            reg.menus.remove(&id).map(|e| (e.focus, e.is_alive))
        });
        if let Some((focus, is_alive)) = target
            && is_alive(cx)
        {
            window.focus(&focus, cx);
        }
        window.refresh();
        return true;
    }
    if m.control || m.alt || m.platform || m.function {
        return false;
    }
    if menu_nav::top_menu_id(window, cx) == Some(FIELD_MENU_ID) {
        let _ = menu_nav::handle_key(event, window, cx);
    }
    true
}

#[derive(Clone, Copy)]
struct RowDef {
    key: &'static str,
    label: &'static str,
    cmd: FieldEditCommand,
    enabled: bool,
}

fn edit_rows(state: FieldMenuState) -> Vec<RowDef> {
    let mut rows = Vec::with_capacity(3);
    if !state.masked {
        rows.push(RowDef {
            key: "cut",
            label: strings::CONTEXT_MENU_EDIT_CUT,
            cmd: FieldEditCommand::Cut,
            enabled: state.has_selection,
        });
        rows.push(RowDef {
            key: "copy",
            label: strings::COMMON_COPY,
            cmd: FieldEditCommand::Copy,
            enabled: state.has_selection,
        });
    }
    rows.push(RowDef {
        key: "paste",
        label: strings::CONTEXT_MENU_EDIT_PASTE,
        cmd: FieldEditCommand::Paste,
        enabled: true,
    });
    rows
}

fn select_all_row(state: FieldMenuState) -> RowDef {
    RowDef {
        key: "select-all",
        label: strings::CONTEXT_MENU_EDIT_SELECT_ALL,
        cmd: FieldEditCommand::SelectAll,
        enabled: state.has_text,
    }
}

fn shortcut_el(cmd: FieldEditCommand, theme: &Theme) -> Div {
    div()
        .flex_none()
        .ml_auto()
        .pl(px(12.0))
        .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
        .text_color(theme.text_quaternary())
        .child(shortcut_label_for(cmd, cfg!(target_os = "macos")))
}

fn build_row(
    spec: RowDef,
    seq: u64,
    focus: &FocusHandle,
    is_alive: &AliveCheck,
    on_command: &CommandHandler,
    theme: &Theme,
) -> menu_nav::NavRow {
    let id = format!("{FIELD_MENU_ID}-{}", spec.key);
    let selector = id.clone();
    let label = spec.label;
    let name = SharedString::from(label);
    let hint = shortcut_el(spec.cmd, theme);
    if spec.enabled {
        let activate: Activate = {
            let focus = focus.clone();
            let is_alive = Rc::clone(is_alive);
            let on_command = Rc::clone(on_command);
            let cmd = spec.cmd;
            Rc::new(move |window, cx| {
                if dismiss_if_seq(window, seq, cx) {
                    if is_alive(cx) {
                        window.focus(&focus, cx);
                        on_command(cmd, window, cx);
                    }
                    window.refresh();
                }
            })
        };
        let on_click = Rc::clone(&activate);
        let on_nav = move |window: &mut Window, cx: &mut App| activate(window, cx);
        let row = menu_row(SharedString::from(id), label, None, false, theme)
            .child(hint)
            .debug_selector(move || selector)
            .role(Role::MenuItem)
            .aria_label(name)
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                on_click(window, cx);
            });
        menu_nav::item(FIELD_MENU_ID, label, theme.floating_hover(), on_nav, row)
    } else {
        let row = menu_row_base(theme)
            .id(SharedString::from(id))
            .cursor_default()
            .opacity(theme.opacity_disabled())
            .child(div().min_w_0().child(label))
            .child(hint)
            .debug_selector(move || selector)
            .role(Role::MenuItem)
            .aria_label(name);
        menu_nav::disabled_item(FIELD_MENU_ID, label, row)
    }
}

/// Renders the open field context menu for `window` at [`z_order::FIELD_MENU`], if any.
pub fn render(theme: &Theme, window: &Window, cx: &App) -> Option<Deferred> {
    let reg = cx.try_global::<FieldMenuRegistry>()?;
    let entry = reg.menus.get(&win_id(window))?;
    if !(entry.is_alive)(cx) {
        return None;
    }
    let (seq, state) = (entry.seq, entry.state);
    let mut surface = menu_surface(theme)
        .w(px(MENU_MIN_WIDTH))
        .debug_selector(|| FIELD_MENU_ID.to_owned())
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .on_mouse_down_out(move |_, window, cx| {
            let _ = dismiss_if_seq(window, seq, cx);
        });
    for spec in edit_rows(state) {
        surface = surface.child(build_row(
            spec,
            seq,
            &entry.focus,
            &entry.is_alive,
            &entry.on_command,
            theme,
        ));
    }
    surface = surface
        .child(menu_separator(theme))
        .child(build_row(
            select_all_row(state),
            seq,
            &entry.focus,
            &entry.is_alive,
            &entry.on_command,
            theme,
        ))
        .child(menu_nav::marker(FIELD_MENU_ID));
    Some(deferred_anchored_menu(
        Anchor::TopLeft,
        state.position,
        None,
        surface,
        z_order::FIELD_MENU,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::point;

    fn snap(has_selection: bool, has_text: bool, masked: bool) -> FieldMenuState {
        FieldMenuState {
            position: point(px(10.0), px(20.0)),
            has_selection,
            has_text,
            masked,
        }
    }

    #[test]
    fn row_visibility_and_enabled_states_match_desktop_and_masking() {
        let empty = edit_rows(snap(false, false, false));
        assert_eq!(
            empty.iter().map(|r| (r.key, r.enabled)).collect::<Vec<_>>(),
            vec![("cut", false), ("copy", false), ("paste", true)]
        );
        assert!(!select_all_row(snap(false, false, false)).enabled);

        let selected = edit_rows(snap(true, true, false));
        assert_eq!(
            selected
                .iter()
                .map(|r| (r.key, r.enabled))
                .collect::<Vec<_>>(),
            vec![("cut", true), ("copy", true), ("paste", true)]
        );
        assert!(select_all_row(snap(true, true, false)).enabled);

        // Masked fields never emit Cut or Copy rows even when text is selected.
        let masked = edit_rows(snap(true, true, true));
        assert_eq!(
            masked
                .iter()
                .map(|r| (r.key, r.enabled))
                .collect::<Vec<_>>(),
            vec![("paste", true)]
        );
        assert!(select_all_row(snap(true, true, true)).enabled);
        assert!(!select_all_row(snap(false, false, true)).enabled);
    }

    #[test]
    fn shortcut_labels_match_platform() {
        assert_eq!(shortcut_label_for(FieldEditCommand::Cut, true), "⌘X");
        assert_eq!(shortcut_label_for(FieldEditCommand::Copy, true), "⌘C");
        assert_eq!(shortcut_label_for(FieldEditCommand::Paste, true), "⌘V");
        assert_eq!(shortcut_label_for(FieldEditCommand::SelectAll, true), "⌘A");
        assert_eq!(shortcut_label_for(FieldEditCommand::Cut, false), "Ctrl+X");
        assert_eq!(shortcut_label_for(FieldEditCommand::Copy, false), "Ctrl+C");
        assert_eq!(shortcut_label_for(FieldEditCommand::Paste, false), "Ctrl+V");
        assert_eq!(
            shortcut_label_for(FieldEditCommand::SelectAll, false),
            "Ctrl+A"
        );
    }

    #[gpui::test]
    fn closed_windows_are_removed_from_field_menu_registry(cx: &mut gpui::TestAppContext) {
        struct Blank;
        impl gpui::Render for Blank {
            fn render(
                &mut self,
                _: &mut Window,
                _: &mut gpui::Context<Self>,
            ) -> impl gpui::IntoElement {
                div()
            }
        }
        let state = FieldMenuState {
            position: gpui::point(px(10.0), px(10.0)),
            has_selection: false,
            has_text: true,
            masked: false,
        };
        let main = cx.add_window(|_, _| Blank);
        let _ = main.update(cx, |_, w, cx| {
            let fh = cx.focus_handle();
            open(state, fh, |_| true, |_, _, _| {}, w, cx);
        });
        for _ in 0..15 {
            let win = cx.add_window(|_, _| Blank);
            let _ = win.update(cx, |_, w, cx| {
                let fh = cx.focus_handle();
                claim_right_click(state.position, w, cx);
                open(state, fh, |_| true, |_, _, _| {}, w, cx);
                w.remove_window();
            });
            cx.run_until_parked();
        }
        let (menus, claimed) = cx.read(|cx| {
            cx.try_global::<FieldMenuRegistry>()
                .map_or((0, 0), |r| (r.menus.len(), r.claimed.len()))
        });
        assert_eq!(
            (menus, claimed),
            (1, 0),
            "closed windows must be evicted from FieldMenuRegistry"
        );
    }
}
