//! Layout editor: floating preset card, one-action reset, and zone grid editor.
//!
//! Built directly on [`wings_shell::split_layout::SplitLayout`] and the existing Portal dock
//! columns — no second layout model. When closed, [`State`] is `None` and attaches zero
//! elements, subscriptions, or timers.

#[cfg(test)]
mod extra_tests;
pub(crate) mod grid;
mod grid_tree;
pub(crate) mod presets;
#[cfg(test)]
mod tests;
mod view;
mod zone_view;

use std::cell::Cell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{
    AppContext, BorrowAppContext, Bounds, Context, Div, Entity, Focusable, Global, KeyDownEvent,
    ParentElement, Pixels, Subscription, Window,
};
use wings_composer::input::{ComposerInput, ComposerInputEvent};
use wings_i18n::generated::strings as s;
use wings_shell::frame::{DEFAULT_OVERVIEW_WIDTH, DEFAULT_SIDEBAR_WIDTH};
use wings_shell::model::{CommandItem, NavDestination, ShellAction, ToastTone as Tone};
use wings_shell::narrow::WidthClass;
use wings_shell::tab_bar::CMD_VIEW_LAYOUT_EDITOR;
use wings_ui::Theme;

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::window_tabs::splits::Layout;
use crate::workspace::WingsWorkspace;

use self::grid::{
    GridLayout, Orientation, from_saved_splits, grid_to_tree, init_columns, merge_zones,
    tree_to_split_layout,
};
use self::presets::LayoutPreset;

type Ws = WingsWorkspace;

#[derive(Clone, Copy, Default)]
struct LastCardPos(Option<(f32, f32)>);
impl Global for LastCardPos {}

#[derive(Default)]
struct SessionPresets(HashMap<PathBuf, Vec<LayoutPreset>>);
impl Global for SessionPresets {}

pub(super) struct CardDrag {
    pub(super) offset_x: f32,
    pub(super) offset_y: f32,
}

pub(super) struct NameField {
    pub(super) input: Entity<ComposerInput>,
    _events: Subscription,
}

#[derive(Clone, Copy)]
pub(super) struct SplitPreview {
    pub(super) zone: usize,
    pub(super) orientation: Orientation,
    pub(super) position: i32,
}

#[derive(Clone, Copy)]
pub(super) struct DragSelect {
    pub(super) start: (i32, i32),
    pub(super) current: (i32, i32),
    pub(super) dragged: bool,
}

#[derive(Clone, Copy)]
pub(super) struct DragResizer {
    pub(super) index: usize,
    pub(super) start_px: f32,
    pub(super) applied: i32,
}

pub(super) struct ZoneEditorState {
    pub(super) model: GridLayout,
    pub(super) template_count: usize,
    pub(super) shift: bool,
    pub(super) preview: Option<SplitPreview>,
    pub(super) selection: Vec<usize>,
    pub(super) drag_select: Option<DragSelect>,
    pub(super) drag_resizer: Option<DragResizer>,
    pub(super) canvas_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) name_input: Entity<ComposerInput>,
}

pub(crate) struct State {
    pub(super) custom: Vec<LayoutPreset>,
    pub(super) active_preset: Option<String>,
    pub(super) pos: Option<(f32, f32)>,
    pub(super) drag: Option<CardDrag>,
    pub(super) saving: Option<NameField>,
    pub(super) zone: Option<ZoneEditorState>,
    path: Option<PathBuf>,
    file_unreadable: Option<presets::UnreadableReason>,
}

pub(crate) fn is_open(ws: &Ws) -> bool {
    ws.live.layout_editor.is_some()
}

pub(crate) fn is_zone_open(ws: &Ws) -> bool {
    ws.live
        .layout_editor
        .as_ref()
        .is_some_and(|st| st.zone.is_some())
}

pub(crate) fn owns_input(ws: &Ws, handle: &gpui::FocusHandle, cx: &gpui::App) -> bool {
    let Some(st) = ws.live.layout_editor.as_ref() else {
        return false;
    };
    st.saving
        .as_ref()
        .is_some_and(|f| f.input.focus_handle(cx) == *handle)
        || st
            .zone
            .as_ref()
            .is_some_and(|z| z.name_input.focus_handle(cx) == *handle)
}

fn eligible(ws: &Ws) -> bool {
    ws.shell.active_nav == NavDestination::Chats && !ws.show_connect() && ws.chat_owner.is_none()
}

pub(crate) fn offer(ws: &mut Ws) {
    if !eligible(ws) || !ws.is_live_mode() || ws.shell.narrow.width == WidthClass::Compact {
        return;
    }
    let mut item = CommandItem::new(CMD_VIEW_LAYOUT_EDITOR, s::TITLEBAR_LAYOUT_EDITOR);
    item.active = is_open(ws);
    ws.shell.commands.push(item);
}

pub(crate) fn open(ws: &mut Ws, _window: &mut Window, cx: &mut Context<Ws>) {
    if !eligible(ws) || is_open(ws) {
        return;
    }
    ws.shell.tab_menu_open = false;
    ws.shell.command_palette_open = false;
    ws.workspace.transcript.approval_ui.menu = None;
    let path = presets::default_path();
    let (custom, file_unreadable) = load_for_run(path.as_deref(), cx);
    let pos = cx.try_global::<LastCardPos>().and_then(|p| p.0);
    ws.live.layout_editor = Some(Box::new(State {
        custom,
        active_preset: None,
        pos,
        drag: None,
        saving: None,
        zone: None,
        path,
        file_unreadable,
    }));
    cx.notify();
}

pub(crate) fn close(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    let Some(state) = ws.live.layout_editor.take() else {
        return;
    };
    cx.set_global(LastCardPos(state.pos));
    crate::menu_gate::restore_focus_if_clear(ws, window, cx);
    cx.notify();
}

pub(crate) fn toggle(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) -> bool {
    if is_open(ws) {
        close(ws, window, cx);
        return true;
    }
    if !eligible(ws) {
        return false;
    }
    open(ws, window, cx);
    is_open(ws)
}

fn load_state(
    path: Option<&std::path::Path>,
) -> (Vec<LayoutPreset>, Option<presets::UnreadableReason>) {
    let Some(path) = path else {
        return (Vec::new(), None);
    };
    let loaded = presets::load_with_status(path);
    let unreadable = match loaded.status {
        presets::LoadStatus::Unreadable(reason) => Some(reason),
        presets::LoadStatus::Ok | presets::LoadStatus::Missing => None,
    };
    (loaded.presets, unreadable)
}

fn load_for_run(
    path: Option<&std::path::Path>,
    cx: &gpui::App,
) -> (Vec<LayoutPreset>, Option<presets::UnreadableReason>) {
    let (mut custom, file_unreadable) = load_state(path);
    if let Some(cached) = path.and_then(|p| cx.try_global::<SessionPresets>()?.0.get(p)) {
        custom = cached.clone();
    }
    (custom, file_unreadable)
}

fn persist_custom(ws: &mut Ws, deleted: bool, cx: &mut Context<Ws>) {
    let (path, snapshot, res) = {
        let Some(st) = ws.live.layout_editor.as_ref() else {
            return;
        };
        let Some(path) = st.path.as_deref() else {
            return;
        };
        let res = if let Some(reason) = st.file_unreadable {
            Err(presets::SaveError::Unreadable(reason))
        } else {
            presets::save_to(path, &st.custom)
        };
        let snapshot = matches!(
            res,
            Err(presets::SaveError::Unreadable(_) | presets::SaveError::Io)
        )
        .then(|| st.custom.clone());
        (path.to_path_buf(), snapshot, res)
    };
    let Err(err) = res else {
        if cx.has_global::<SessionPresets>() {
            cx.update_global::<SessionPresets, _>(|g, _| {
                g.0.remove(&path);
            });
        }
        return;
    };
    if let Some(custom) = snapshot {
        cx.update_default_global::<SessionPresets, _>(|g, _| {
            g.0.insert(path, custom);
        });
    }
    let msg = match (err, deleted) {
        (presets::SaveError::TooMany, _) => {
            "You can save up to 32 layouts — delete one first to add another."
        }
        (presets::SaveError::Unreadable(presets::UnreadableReason::NewerVersion), false) => {
            "This layout works until you quit, but it was not saved so your newer layouts file stays safe."
        }
        (presets::SaveError::Unreadable(_), false) => {
            "This layout works until you quit, but it was not saved because your layouts file could not be read."
        }
        (presets::SaveError::Unreadable(_), true) => {
            "That change lasts until you quit because your layouts file could not be read."
        }
        (presets::SaveError::Io, false) => {
            "This layout works until you quit, but it could not be saved."
        }
        (presets::SaveError::Io, true) => {
            "That change lasts until you quit because it could not be saved."
        }
    };
    ws.toast(msg, None, Tone::Warning, cx);
}

#[cfg(test)]
pub(super) fn set_path_for_test(ws: &mut Ws, path: Option<PathBuf>, cx: &gpui::App) {
    if let Some(st) = ws.live.layout_editor.as_mut() {
        let (custom, file_unreadable) = load_for_run(path.as_deref(), cx);
        st.custom = custom;
        st.file_unreadable = file_unreadable;
        st.path = path;
    }
}

pub(super) fn begin_save_current(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    let Some(st) = ws.live.layout_editor.as_mut() else {
        return;
    };
    let input = cx.new(|cx| {
        ComposerInput::new(s::ZONES_NAME_LAYOUT_PLACEHOLDER, true, cx).with_primary_selection()
    });
    window.focus(&input.focus_handle(cx), cx);
    let events = cx.subscribe_in(&input, window, |ws, _, ev, window, cx| match ev {
        ComposerInputEvent::Submit(_) => commit_save_current(ws, window, cx),
        ComposerInputEvent::Escape => cancel_save_current(ws, window, cx),
        _ => {}
    });
    st.saving = Some(NameField {
        input,
        _events: events,
    });
    cx.notify();
}

pub(super) fn cancel_save_current(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    if let Some(st) = ws.live.layout_editor.as_mut() {
        st.saving = None;
    }
    window.focus(&ws.focus, cx);
    cx.notify();
}

pub(super) fn commit_save_current(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    let Some(raw) = ws
        .live
        .layout_editor
        .as_ref()
        .and_then(|s| s.saving.as_ref())
        .map(|f| f.input.read(cx).text().to_owned())
    else {
        return;
    };
    let name = presets::clean_name(&raw);
    let grid = ws
        .live
        .splits
        .as_ref()
        .and_then(|l| from_saved_splits(&l.tree.save()));
    let sidebar_open = ws.shell.sidebar_open;
    let right_open = right_panel_visible(ws);
    let flipped = ws.shell.panes_flipped;
    let at_limit = ws
        .live
        .layout_editor
        .as_ref()
        .is_some_and(|st| st.custom.len() >= presets::MAX_PRESETS);
    if at_limit {
        ws.toast(
            "You can save up to 32 layouts — delete one first to add another.",
            None,
            Tone::Warning,
            cx,
        );
        return;
    }
    if let Some(st) = ws.live.layout_editor.as_mut() {
        let id = presets::make_user_id(&name, &st.custom);
        st.custom.push(LayoutPreset {
            id: id.clone(),
            name,
            sidebar_open,
            right_open,
            flipped,
            grid,
        });
        st.active_preset = Some(id);
        st.saving = None;
    }
    persist_custom(ws, false, cx);
    window.focus(&ws.focus, cx);
    cx.notify();
}

pub(super) fn delete_preset(ws: &mut Ws, id: &str, cx: &mut Context<Ws>) {
    if let Some(st) = ws.live.layout_editor.as_mut() {
        st.custom.retain(|p| p.id != id);
        if st.active_preset.as_deref() == Some(id) {
            st.active_preset = None;
        }
    } else {
        return;
    }
    persist_custom(ws, true, cx);
    cx.notify();
}

pub(crate) fn open_zone_editor(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    if !is_open(ws) {
        return;
    }
    crate::menu_gate::remember_dialog_opener(ws, Some(window), cx);
    ws.workspace.composer.focused = false;
    if let Some(pane) = ws.front_pane(cx) {
        pane.update(cx, |chat, _| chat.workspace.composer.focused = false);
    }
    let input = cx.new(|cx| {
        ComposerInput::new(s::ZONES_NAME_LAYOUT_PLACEHOLDER, true, cx).with_primary_selection()
    });
    if let Some(st) = ws.live.layout_editor.as_mut() {
        st.saving = None;
        st.zone = Some(ZoneEditorState {
            model: init_columns(3),
            template_count: 3,
            shift: false,
            preview: None,
            selection: Vec::new(),
            drag_select: None,
            drag_resizer: None,
            canvas_bounds: Rc::new(Cell::new(None)),
            name_input: input,
        });
        window.focus(&ws.focus, cx);
        cx.notify();
    }
}

pub(crate) fn close_zone_editor(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    if let Some(st) = ws.live.layout_editor.as_mut() {
        st.zone = None;
    }
    crate::menu_gate::restore_focus_if_clear(ws, window, cx);
    cx.notify();
}

pub(super) fn merge_selected_zones(ws: &mut Ws, cx: &mut Context<Ws>) {
    if let Some(z) = ws.live.layout_editor.as_mut().and_then(|s| s.zone.as_mut())
        && z.selection.len() > 1
    {
        z.model = merge_zones(&z.model, &z.selection);
        z.selection.clear();
        cx.notify();
    }
}

pub(super) fn save_and_apply_zone(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    let Some((raw, model)) = ws
        .live
        .layout_editor
        .as_ref()
        .and_then(|s| s.zone.as_ref())
        .map(|z| (z.name_input.read(cx).text().to_owned(), z.model.clone()))
    else {
        return;
    };
    let Some(node) = grid_to_tree(&model) else {
        return;
    };
    let name = presets::clean_name(&raw);
    let right_open = right_panel_visible(ws);
    let at_limit = ws
        .live
        .layout_editor
        .as_ref()
        .is_some_and(|st| st.custom.len() >= presets::MAX_PRESETS);
    if at_limit {
        ws.toast(
            "You can save up to 32 layouts — delete one first to add another.",
            None,
            Tone::Warning,
            cx,
        );
        return;
    }
    let preset = {
        let Some(st) = ws.live.layout_editor.as_mut() else {
            return;
        };
        let id = presets::make_user_id(&name, &st.custom);
        let item = LayoutPreset {
            id: id.clone(),
            name,
            sidebar_open: ws.shell.sidebar_open,
            right_open,
            flipped: ws.shell.panes_flipped,
            grid: Some(node),
        };
        st.custom.push(item.clone());
        st.active_preset = Some(id);
        st.zone = None;
        item
    };
    persist_custom(ws, false, cx);
    crate::menu_gate::restore_focus_if_clear(ws, window, cx);
    apply_preset(ws, &preset, window, cx);
}

pub(super) fn right_panel_visible(ws: &Ws) -> bool {
    ws.shell.overview_open || ws.browser_pane.tools.front().is_some() || ws.browser_pane.is_active()
}

pub(super) fn set_right_panel(ws: &mut Ws, open: bool, cx: &mut Context<Ws>) {
    let currently = right_panel_visible(ws);
    if currently == open {
        return;
    }
    if open {
        ws.shell.overview_open = true;
    } else if ws.browser_pane.tools.front().is_some() || ws.browser_pane.is_active() {
        let _ = crate::right_panel::toggle_panel(ws, cx);
        ws.shell.overview_open = false;
    } else {
        ws.shell.overview_open = false;
    }
}

fn ordered_window_views(ws: &Ws) -> Vec<String> {
    let mut out: Vec<String> = ws
        .shell
        .tabs
        .iter()
        .filter_map(|t| ws.live.tab_view_ids.get(&t.id).copied())
        .map(|v| v.to_string())
        .collect();
    if let Some(front) = ws.front_chat().map(|v| v.to_string())
        && let Some(pos) = out.iter().position(|v| v == &front)
    {
        out.swap(0, pos);
    }
    out
}

fn apply_grid(ws: &mut Ws, grid: Option<&grid::GridNode>, cx: &mut Context<Ws>) {
    let Some(node) = grid.filter(|n| n.leaf_count() > 1) else {
        if ws.live.splits.is_some() {
            crate::workspace::chat_host::work::collapse(&mut ws.live);
        }
        return;
    };
    let views = ordered_window_views(ws);
    if views.len() < 2 {
        if ws.live.splits.is_some() {
            crate::workspace::chat_host::work::collapse(&mut ws.live);
        }
        ws.toast(
            "Open another chat to split side by side",
            None,
            Tone::Neutral,
            cx,
        );
        return;
    }
    if let Some(tree) = tree_to_split_layout(node, &views)
        && tree.is_split()
    {
        Layout::install(ws, tree, cx);
    }
}

fn flush_and_select(ws: &mut Ws, front: Option<u64>, window: &mut Window, cx: &mut Context<Ws>) {
    if let Some(view) = front
        && cx.has_global::<Pcg>()
    {
        cx.update_global::<Pcg, _>(|g, _| {
            if let Some(idx) = g.0.index_of(view) {
                g.0.select(idx);
            }
        });
    }
    ws.persist_ui_prefs();
    if ws.is_live_mode() {
        ws.sync_live_after(window, cx);
        crate::window_tabs::keep(ws, window, cx);
    }
    cx.notify();
}

pub(crate) fn apply_preset(
    ws: &mut Ws,
    preset: &LayoutPreset,
    window: &mut Window,
    cx: &mut Context<Ws>,
) {
    crate::tab_actions::flush_window_drafts(ws, cx);
    ws.flush_live_draft_now(cx);
    let front = ws.front_chat();
    if ws.shell.panes_flipped != preset.flipped {
        crate::interface_mode::dock_order::flip(ws, cx);
    }
    ws.shell.sidebar_open = preset.sidebar_open;
    let simple = crate::interface_mode::is_simple(cx);
    set_right_panel(ws, !simple && preset.right_open, cx);
    apply_grid(ws, (!simple).then_some(preset.grid.as_ref()).flatten(), cx);
    if let Some(st) = ws.live.layout_editor.as_mut() {
        st.active_preset = Some(preset.id.clone());
    }
    flush_and_select(ws, front, window, cx);
}

pub(crate) fn reset_layout(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    crate::tab_actions::flush_window_drafts(ws, cx);
    ws.flush_live_draft_now(cx);
    let front = ws.front_chat();
    if ws.live.splits.is_some() {
        crate::workspace::chat_host::work::collapse(&mut ws.live);
    }
    if ws.shell.panes_flipped {
        crate::interface_mode::dock_order::flip(ws, cx);
    }
    let simple = crate::interface_mode::is_simple(cx);
    ws.shell.sidebar_open = true;
    set_right_panel(ws, false, cx);
    ws.shell.rail_collapsed = false;
    ws.shell.show_tab_bar = true;
    ws.shell.tab_bar_hidden = Some(false);
    ws.shell.narrow.sheet = None;
    ws.shell.sidebar_width = DEFAULT_SIDEBAR_WIDTH;
    ws.shell.overview_width = DEFAULT_OVERVIEW_WIDTH;
    crate::right_panel::resize(ws, None, cx);
    let want_status = !simple;
    if ws.shell.status_bar_open != want_status {
        ws.handle_shell_action(ShellAction::ToggleStatusBar, window, cx);
    }
    if let Some(st) = ws.live.layout_editor.as_mut() {
        st.active_preset = Some(if simple { "sidebar-left" } else { "default" }.into());
    }
    flush_and_select(ws, front, window, cx);
}

pub(crate) fn handle_capture_key(
    ws: &mut Ws,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut Context<Ws>,
) -> bool {
    if !is_open(ws) {
        return false;
    }
    if !is_zone_open(ws) {
        let higher_modal = crate::menu_gate::any_surface(
            ws,
            window,
            cx,
            crate::menu_gate::LAYER | crate::menu_gate::EXTRA_MODAL,
        ) || crate::narrow_glue::overview_sheet(ws);
        // The approval dropdown sits below MODAL_CONTENT and yields to APPROVAL_COVER.
        let higher_popup = crate::menu_gate::any_popup_open(ws, window, cx)
            && ws.workspace.transcript.approval_ui.menu.is_none();
        if higher_modal || higher_popup {
            return false;
        }
    }
    let is_mac = cfg!(target_os = "macos");
    if let Some(combo) = crate::keymap::combo_from_keystroke(&event.keystroke, is_mac)
        && crate::keymap_glue::with_keymap(cx, |m| {
            m.actions_for(&combo).iter().any(|a| a == "layout.editMode")
        })
    {
        close(ws, window, cx);
        cx.stop_propagation();
        return true;
    }
    let key = event.keystroke.key.as_str();
    let plain = !event.keystroke.modifiers.modified();
    let (has_zone, zone_input, save_input) = {
        let Some(st) = ws.live.layout_editor.as_ref() else {
            return false;
        };
        (
            st.zone.is_some(),
            st.zone.as_ref().map(|z| z.name_input.clone()),
            st.saving.as_ref().map(|f| f.input.clone()),
        )
    };
    if let Some(input) = zone_input {
        if let Some(z) = ws.live.layout_editor.as_mut().and_then(|s| s.zone.as_mut()) {
            let next = event.keystroke.modifiers.shift;
            if z.shift != next {
                z.shift = next;
                cx.notify();
            }
        }
        if input.focus_handle(cx).is_focused(window) {
            if plain && key == "escape" {
                if input.read(cx).text().is_empty() {
                    close_zone_editor(ws, window, cx);
                } else {
                    input.update(cx, |i, cx| i.set_text("", cx));
                    window.focus(&ws.focus, cx);
                }
                cx.stop_propagation();
                return true;
            }
            if plain && key == "enter" {
                save_and_apply_zone(ws, window, cx);
                cx.stop_propagation();
                return true;
            }
            return false;
        }
        if plain && key == "escape" {
            close_zone_editor(ws, window, cx);
            cx.stop_propagation();
            return true;
        }
        let m = event.keystroke.modifiers;
        if !m.control
            && !m.platform
            && !m.alt
            && !matches!(key, "shift" | "control" | "alt" | "platform")
        {
            cx.stop_propagation();
            window.prevent_default();
            return true;
        }
        return false;
    }
    if let Some(input) = save_input
        && input.focus_handle(cx).is_focused(window)
    {
        if plain && key == "escape" {
            if !event.is_held {
                cancel_save_current(ws, window, cx);
            }
            cx.stop_propagation();
            return true;
        }
        if plain && key == "enter" {
            if !event.is_held {
                commit_save_current(ws, window, cx);
            }
            cx.stop_propagation();
            return true;
        }
        return false;
    }
    if plain && key == "escape" && !has_zone {
        if !event.is_held {
            close(ws, window, cx);
        }
        cx.stop_propagation();
        return true;
    }
    false
}

pub(crate) fn attach(ws: &Ws, root: Div, theme: &Theme, window: &Window, cx: &Context<Ws>) -> Div {
    let Some(state) = ws.live.layout_editor.as_deref() else {
        return root;
    };
    if ws.chat_owner.is_some() {
        return root;
    }
    if let Some(zone) = state.zone.as_ref() {
        root.child(zone_view::render(zone, theme, window, cx))
    } else {
        root.child(view::render(ws, state, theme, window, cx))
    }
}
