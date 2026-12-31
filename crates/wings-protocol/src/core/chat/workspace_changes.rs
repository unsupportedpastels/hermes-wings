//! Which folders finished tool calls may have changed, so views of a chat's files know when to
//! read again instead of polling (Desktop `store/workspace-events.ts`).

use std::collections::VecDeque;

use serde_json::Value;

/// Most changes kept; a reader further behind is told that anything may have changed.
const MAX_RECENT: usize = 64;

/// Words in the names of tools that can write files. Readers such as `read_file` match none.
const WRITING: &[&str] = &[
    "terminal", "shell", "exec", "bash", "command", "write", "edit", "patch", "replace", "apply",
    "create", "delete", "remove", "move", "rename", "mkdir", "format",
];
/// Argument names a tool that changes one file uses for its path.
const PATH_KEYS: &[&str] = &[
    "path",
    "file_path",
    "filename",
    "file",
    "target_file",
    "new_path",
    "dest",
    "destination",
];

/// The changes a reader has not seen yet.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Changed {
    /// Any folder may have changed.
    pub everything: bool,
    /// Folders holding changed files, as the gateway spelled them.
    pub dirs: Vec<String>,
}

/// A running record of one chat's file changes.
#[derive(Clone, Debug, Default)]
pub struct WorkspaceChanges {
    revision: u64,
    /// The latest changes, oldest first; `None` when the tool's target is unknown.
    recent: VecDeque<Option<String>>,
}

impl WorkspaceChanges {
    /// Grows by one for every change.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// What changed after `seen`, or `None` when nothing did.
    pub fn since(&self, seen: u64) -> Option<Changed> {
        let missed = usize::try_from(self.revision.saturating_sub(seen)).unwrap_or(usize::MAX);
        if missed == 0 {
            return None;
        }
        let mut out = Changed {
            everything: missed > self.recent.len(),
            dirs: Vec::new(),
        };
        for change in self.recent.iter().rev().take(missed) {
            match change {
                Some(dir) if !out.dirs.contains(dir) => out.dirs.push(dir.clone()),
                Some(_) => {}
                None => out.everything = true,
            }
        }
        Some(out)
    }

    /// Records a finished tool call when it may have changed files.
    pub(in crate::core) fn note_tool(&mut self, payload: &Value) {
        if !may_write(payload) {
            return;
        }
        self.revision += 1;
        self.recent.push_back(changed_dir(payload));
        if self.recent.len() > MAX_RECENT {
            self.recent.pop_front();
        }
    }
}

fn may_write(payload: &Value) -> bool {
    let diff = payload["inline_diff"].as_str();
    if diff.is_some_and(|d| !crate::ansi::clean_diff(d).trim().is_empty()) {
        return true;
    }
    let name = ["name", "tool_name", "tool"]
        .iter()
        .find_map(|k| payload[*k].as_str().filter(|n| !n.is_empty()));
    let name = name.unwrap_or_default().to_ascii_lowercase();
    WRITING.iter().any(|word| name.contains(word))
}

/// The folder of the one file a tool changed, when its arguments give an absolute path.
fn changed_dir(payload: &Value) -> Option<String> {
    let args = ["args", "arguments"].iter().map(|k| &payload[*k]);
    let args = args.into_iter().find(|a| a.is_object())?;
    let path = PATH_KEYS
        .iter()
        .find_map(|k| args[*k].as_str().map(str::trim).filter(|p| !p.is_empty()))?;
    let path = path.trim_end_matches(['/', '\\']);
    let drive = path.as_bytes().get(1) == Some(&b':');
    if !(path.starts_with(['/', '\\']) || drive) {
        return None;
    }
    let (dir, _) = path.rsplit_once(['/', '\\'])?;
    Some(if dir.is_empty() { "/" } else { dir }.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn note(changes: &mut WorkspaceChanges, name: &str, args: Value) {
        changes.note_tool(&json!({ "name": name, "args": args }));
    }

    #[test]
    fn only_tools_that_write_count() {
        let mut changes = WorkspaceChanges::default();
        for name in ["read_file", "search_files", "web_search", "todo", ""] {
            note(&mut changes, name, json!({ "path": "/w/a" }));
        }
        assert_eq!(changes.since(0), None);
        changes.note_tool(&json!({ "name": "custom", "inline_diff": "+x" }));
        assert!(changes.since(0).expect("a diff").everything);
        assert_eq!(changes.revision(), 1);
    }

    #[test]
    fn one_file_names_its_folder_and_the_rest_is_unknown() {
        let mut changes = WorkspaceChanges::default();
        note(&mut changes, "write_file", json!({ "path": "/w/src/a.rs" }));
        note(&mut changes, "patch", json!({ "path": "/w/src/b.rs" }));
        note(&mut changes, "write_file", json!({ "path": "C:\\w\\c.rs" }));
        note(&mut changes, "write_file", json!({ "path": "/top" }));
        let seen = changes.revision();
        let all = changes.since(0).expect("changes");
        assert!(!all.everything);
        assert_eq!(all.dirs, ["/", "C:\\w", "/w/src"]);
        assert_eq!(changes.since(seen), None);
        for args in [
            json!({ "path": "rel/a.rs" }),
            json!({ "command": "make" }),
            json!(null),
        ] {
            note(&mut changes, "terminal", args);
            let now = changes.revision();
            let last = changes.since(now - 1).expect("change");
            assert!(last.everything && last.dirs.is_empty());
        }
    }

    #[test]
    fn a_reader_far_behind_is_told_everything_changed() {
        let mut changes = WorkspaceChanges::default();
        for _ in 0..=MAX_RECENT {
            note(&mut changes, "write_file", json!({ "path": "/w/a" }));
        }
        assert!(changes.since(0).expect("changes").everything);
        assert!(!changes.since(1).expect("changes").everything);
    }
}
