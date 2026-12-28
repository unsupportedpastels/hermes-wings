//! Keyboard control of the file tree.

use gpui::{KeyDownEvent, ScrollStrategy, Window};

use super::super::{Cx, Ws, state};
use super::{activate, begin_rename, edit, lines, preview, set_open};

/// Whether the key is pressed with Cmd on macOS and with Ctrl elsewhere, and nothing else.
pub(super) fn is_main(event: &KeyDownEvent) -> bool {
    let m = event.keystroke.modifiers;
    let (main, other) = if cfg!(target_os = "macos") {
        (m.platform, m.control)
    } else {
        (m.control, m.platform)
    };
    main && !other && !m.alt && !m.shift
}

/// Picks lines of the previewed file.
fn preview_key(shown: &mut preview::Shown, event: &KeyDownEvent) -> bool {
    let (key, m) = (event.keystroke.key.as_str(), event.keystroke.modifiers);
    if m.platform || m.control || m.alt {
        return false;
    }
    if key == "escape" && shown.pick.take().is_some() {
        return true;
    }
    shown.shows_source() && lines::step(shown, key, m.shift)
}

/// Handles a key pressed while the tree has focus.
pub(crate) fn handle(ws: &mut Ws, event: &KeyDownEvent, window: &mut Window, cx: &mut Cx<'_>) {
    let m = event.keystroke.modifiers;
    let files = &mut state(ws).files;
    if files.export.is_some() {
        if event.keystroke.key == "escape" && !m.modified() {
            files.export = None;
            cx.stop_propagation();
            crate::menu_gate::restore_focus_if_clear(ws, window, cx);
            cx.notify();
        }
        return;
    }
    if let Some(shown) = files.preview.as_mut() {
        let finding = shown.find.as_ref();
        if shown.edit.is_some() || finding.is_some_and(|f| f.is_focused(window, cx)) {
            return;
        }
        if preview_key(shown, event) {
            cx.stop_propagation();
            return cx.notify();
        }
        let key = event.keystroke.key.as_str();
        if key == "e" && !m.modified() && edit::is_offered(shown) {
            cx.stop_propagation();
            edit::begin(ws, window, cx);
        } else if key == "l"
            && is_main(event)
            && shown.shows_source()
            && lines::attach_pick(ws, window, cx)
        {
            cx.stop_propagation();
        } else if key == "escape" && !m.modified() {
            cx.stop_propagation();
            preview::close(ws, cx);
        }
        return;
    }
    let key = event.keystroke.key.as_str();
    if files.menu.is_some() {
        if key == "escape" && !m.modified() {
            files.menu = None;
            cx.stop_propagation();
            crate::menu_gate::restore_focus_if_clear(ws, window, cx);
            cx.notify();
        }
        return;
    }
    if m.modified() || files.renaming.is_some() {
        return;
    }
    let rows = files.visible_rows();
    let at = rows
        .iter()
        .position(|r| Some(&r.entry.path) == files.selected.as_ref());
    let row = at.and_then(|i| rows.get(i)).cloned();
    let last = rows.len().saturating_sub(1);
    let target = match key {
        "down" => at.map_or(0, |i| (i + 1).min(last)),
        "up" => at.map_or(last, |i| i.saturating_sub(1)),
        "home" => 0,
        "end" => last,
        "right" | "left" | "enter" | "f2" | "space" => {
            let Some(row) = row else { return };
            cx.stop_propagation();
            match key {
                "right" if row.entry.is_dir && !row.open => {
                    set_open(ws, &row.entry.path, true, cx);
                }
                "left" if row.open => set_open(ws, &row.entry.path, false, cx),
                "left" => {
                    let parent =
                        at.and_then(|i| rows[..i].iter().rposition(|r| r.depth < row.depth));
                    if let Some(parent) = parent {
                        select(ws, &rows[parent].entry.path, parent, cx);
                    }
                }
                "enter" | "f2" if state(ws).files.can_rename => {
                    begin_rename(ws, row.entry, window, cx);
                }
                "enter" | "space" => activate(ws, &row.entry, cx),
                _ => {}
            }
            return;
        }
        _ => return,
    };
    cx.stop_propagation();
    if let Some(row) = rows.get(target) {
        select(ws, &row.entry.path, target, cx);
    }
}

fn select(ws: &mut Ws, path: &str, at: usize, cx: &mut Cx<'_>) {
    let files = &mut state(ws).files;
    files.selected = Some(path.to_owned());
    files.scroll.scroll_to_item(at, ScrollStrategy::Nearest);
    cx.notify();
}
