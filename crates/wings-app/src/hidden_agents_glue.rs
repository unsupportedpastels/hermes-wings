//! Hides and restores sidebar agents, persisting the choice to `hidden_sidebar_agents`.

use std::path::Path;

use gpui::Context;

use crate::live_project::live_sidebar_hydrate::clear_hidden_agents_cache;
use crate::prefs;
use crate::workspace::WingsWorkspace;

/// Returns `current` with `key` added or removed, or `None` when nothing would change.
fn with_agent_hidden(current: &[String], key: &str, hidden: bool) -> Option<Vec<String>> {
    if key.is_empty() || current.iter().any(|item| item == key) == hidden {
        return None;
    }
    let mut next: Vec<String> = current.iter().filter(|i| *i != key).cloned().collect();
    if hidden {
        next.push(key.to_owned());
    }
    Some(next)
}

impl WingsWorkspace {
    /// Hides or restores the sidebar agent named by `key`: a local profile slug, or an encoded
    /// fleet target for an agent on another machine. Returns `true` when the sidebar changed.
    pub fn set_sidebar_agent_hidden(
        &mut self,
        key: &str,
        hidden: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        self.set_sidebar_agent_hidden_at(key, hidden, None, cx)
    }

    fn set_sidebar_agent_hidden_at(
        &mut self,
        key: &str,
        hidden: bool,
        path: Option<&Path>,
        cx: &mut Context<Self>,
    ) -> bool {
        let persists = self.options.state_preset.is_none();
        // Start from disk so a choice made in another window is kept.
        let saved = persists
            .then(|| path.map_or_else(prefs::load_hidden_agents, prefs::load_hidden_agents_from))
            .flatten();
        let current = saved.unwrap_or_else(|| self.workspace.sidebar.hidden_agents.clone());
        let next = with_agent_hidden(&current, key.trim(), hidden);
        if persists && let Some(list) = &next {
            let _ = match path {
                Some(p) => prefs::save_hidden_agents_to(p, list).is_ok(),
                None => prefs::save_hidden_agents(list),
            };
            clear_hidden_agents_cache();
        }
        let list = next.unwrap_or(current);
        if self.workspace.sidebar.hidden_agents == list {
            return false;
        }
        self.workspace.sidebar.hidden_agents = list;
        cx.notify();
        true
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::path::PathBuf;

    use wings_sidebar::state::encode_fleet_agent_target;

    use super::*;
    use crate::globals::register_globals;
    use crate::live_project::live_sidebar_hydrate::load_hidden_agents_cached_at;
    use crate::{RuntimeOptions, install_test_guards};

    fn temp_prefs(tag: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("wings-hidden-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        (dir.clone(), dir.join(prefs::PREFS_FILE_NAME))
    }

    fn sv(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn hidden_agents_list_changes_only_when_needed() {
        let current = sv(&["scout", "atlas"]);
        assert_eq!(with_agent_hidden(&current, "scout", true), None);
        assert_eq!(with_agent_hidden(&current, "nova", false), None);
        assert_eq!(with_agent_hidden(&current, "", true), None);
        assert_eq!(
            with_agent_hidden(&current, "nova", true),
            Some(sv(&["scout", "atlas", "nova"]))
        );
        assert_eq!(
            with_agent_hidden(&current, "scout", false),
            Some(sv(&["atlas"]))
        );
    }

    #[test]
    fn hidden_agents_cache_clear_rereads_a_write_with_an_unchanged_stamp() {
        let (dir, path) = temp_prefs("cache");
        let write = |name: &str| {
            fs::write(&path, format!("{{\"hidden_sidebar_agents\":[\"{name}\"]}}")).unwrap();
        };
        write("scout");
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        clear_hidden_agents_cache();
        let read = || load_hidden_agents_cached_at(path.clone());
        assert_eq!(read(), Some(sv(&["scout"])));

        // Same length, inode and timestamp: only clearing the cache reveals the new value.
        write("atlas");
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        assert_eq!(read(), Some(sv(&["scout"])));
        clear_hidden_agents_cache();
        assert_eq!(read(), Some(sv(&["atlas"])));
        clear_hidden_agents_cache();
        let _ = fs::remove_dir_all(&dir);
    }

    #[gpui::test]
    fn hidden_agents_toggle_persists_merges_and_respects_presets(cx: &mut gpui::TestAppContext) {
        install_test_guards();
        let (dir, path) = temp_prefs("toggle");
        let opts = RuntimeOptions {
            fixture_mode: true,
            ..Default::default()
        };
        cx.update(|cx| register_globals(cx, opts.clone(), None));
        let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
        let fleet = encode_fleet_agent_target("node-east", "alpha");
        win.update(cx, |ws, _, cx| {
            ws.workspace.sidebar.hidden_agents.clear();
            let p = Some(path.as_path());
            assert!(ws.set_sidebar_agent_hidden_at(" scout ", true, p, cx));
            assert!(!ws.set_sidebar_agent_hidden_at("scout", true, p, cx));
            assert!(!ws.workspace.sidebar.is_agent_visible("scout"));

            // Another window hid `atlas`; this window's change keeps it.
            prefs::save_hidden_agents_to(&path, &sv(&["scout", "atlas"])).unwrap();
            assert!(ws.set_sidebar_agent_hidden_at(&fleet, true, p, cx));
            let want = sv(&["scout", "atlas", &fleet]);
            assert_eq!(ws.workspace.sidebar.hidden_agents, want);
            assert_eq!(prefs::load_hidden_agents_from(&path), Some(want));

            for key in ["scout", "atlas", fleet.as_str()] {
                assert!(ws.set_sidebar_agent_hidden_at(key, false, p, cx));
            }
            assert_eq!(prefs::load_hidden_agents_from(&path), Some(Vec::new()));

            // Without a prefs path, or under a state preset, only this window changes.
            assert!(ws.set_sidebar_agent_hidden("scout", true, cx));
            ws.options.state_preset = Some("landing".into());
            assert!(ws.set_sidebar_agent_hidden_at("atlas", true, p, cx));
            assert_eq!(ws.workspace.sidebar.hidden_agents, sv(&["scout", "atlas"]));
            assert_eq!(prefs::load_hidden_agents_from(&path), Some(Vec::new()));
        })
        .unwrap();
        let _ = fs::remove_dir_all(&dir);
    }
}
