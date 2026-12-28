//! Keeps the order of the status bar's chips and ends a move on Escape.

use std::path::Path;

use gpui::{Context, KeyDownEvent, Window};
use serde_json::json;
use wings_shell::model::ShellState;

use crate::prefs::{default_path, enqueue_key, read_prefs_object};
use crate::workspace::WingsWorkspace;

const KEY: &str = "status_bar_order";
/// More chips than a bar can hold, with room for plugins that are not loaded.
const MAX: usize = 128;

fn load(path: &Path) -> Vec<String> {
    let saved = read_prefs_object(path);
    let list = saved.as_ref().and_then(|o| o.get(KEY)?.as_array());
    let mut out: Vec<String> = Vec::new();
    for id in list.into_iter().flatten().filter_map(|id| id.as_str()) {
        if !id.is_empty() && out.len() < MAX && !out.iter().any(|known| known == id) {
            out.push(id.to_owned());
        }
    }
    out
}

fn save(path: &Path, order: &[String]) -> std::io::Result<()> {
    enqueue_key(path, KEY, (!order.is_empty()).then(|| json!(order)))
}

pub(crate) fn restore(shell: &mut ShellState) {
    if let Some(path) = default_path() {
        shell.status_order = load(&path);
    }
}

/// Saves the order when a command changed it from `before`.
pub(crate) fn keep(ws: &WingsWorkspace, before: &[String]) {
    let order = &ws.shell.status_order;
    if order != before
        && ws.options.state_preset.is_none()
        && let Some(path) = default_path()
    {
        // It holds for this session even when the file cannot be written.
        let _ = save(&path, order);
    }
}

/// Escape puts a lifted chip back and does nothing else.
pub(crate) fn handle_key(
    ws: &mut WingsWorkspace,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    if event.keystroke.key != "escape" || ws.shell.status_lift.is_none() {
        return false;
    }
    ws.shell.status_lift = None;
    cx.stop_active_drag(window);
    cx.stop_propagation();
    cx.notify();
    true
}

#[cfg(test)]
mod tests {
    use gpui::{Keystroke, TestAppContext};

    use super::*;
    use crate::fixture_loader::LoadedWorkspace;
    use crate::globals::register_globals;
    use crate::prefs::{flush_pending_saves, update_prefs};
    use crate::workspace::ConnectionMode;
    use crate::{RuntimeOptions, install_test_guards};

    #[test]
    fn the_order_survives_a_restart_and_a_reset_leaves_nothing() {
        let dir = std::env::temp_dir().join(format!("wings-status-order-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("wings-prefs.json");
        assert!(load(&path).is_empty());
        let order = vec!["approval-mode".to_owned(), "p/one".to_owned()];
        save(&path, &order).unwrap();
        assert_eq!(load(&path), order);
        update_prefs(&path, |all| {
            all.insert(KEY.into(), json!(["a", "", "a", 3, "b"]));
        })
        .unwrap();
        assert_eq!(load(&path), ["a", "b"]);
        save(&path, &[]).unwrap();
        flush_pending_saves();
        assert!(!read_prefs_object(&path).unwrap().contains_key(KEY));
        std::fs::remove_file(&path).unwrap();
        let _ = std::fs::remove_dir(&dir);
    }

    #[gpui::test]
    fn escape_ends_only_the_move(cx: &mut TestAppContext) {
        install_test_guards();
        let opts = RuntimeOptions::default();
        cx.update(|cx| register_globals(cx, opts.clone(), None));
        let win = cx.add_window(|_, cx| {
            let empty = LoadedWorkspace::empty(None);
            WingsWorkspace::from_loaded(empty, ConnectionMode::Connected, opts, cx)
        });
        win.update(cx, |ws, w, cx| {
            ws.shell.status_bar.cwd_is_home = true;
            ws.shell.notifications_open = true;
            let escape = KeyDownEvent {
                keystroke: Keystroke::parse("escape").unwrap(),
                is_held: false,
                prefer_character_input: false,
            };
            assert!(ws.shell.lift_status_chip("workspace-cwd"));
            ws.handle_key_down(&escape, w, cx);
            assert!(ws.shell.status_lift.is_none() && ws.shell.notifications_open);
            ws.handle_key_down(&escape, w, cx);
            assert!(!ws.shell.notifications_open);
        })
        .unwrap();
    }
}
