//! Changed files as folders or as a flat list.

use std::collections::{BTreeMap, HashSet};

use super::api::Change;

/// One visible row: a folder with its totals, or a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Row {
    pub(super) id: String,
    pub(super) name: String,
    /// Parent folder, shown beside the name in the flat list.
    pub(super) dir: String,
    pub(super) depth: usize,
    pub(super) added: u64,
    pub(super) removed: u64,
    pub(super) open: bool,
    /// The file's position in the change list; `None` for folders.
    pub(super) file: Option<usize>,
}

#[derive(Default)]
struct Folder {
    added: u64,
    removed: u64,
    dirs: BTreeMap<String, Folder>,
    files: Vec<usize>,
}

fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

fn file_row(files: &[Change], at: usize, depth: usize, dir: &str) -> Row {
    let file = &files[at];
    Row {
        id: file.path.clone(),
        name: split(&file.path).1.to_owned(),
        dir: dir.to_owned(),
        depth,
        added: file.added,
        removed: file.removed,
        open: false,
        file: Some(at),
    }
}

pub(super) fn flat(files: &[Change]) -> Vec<Row> {
    let mut order: Vec<usize> = (0..files.len()).collect();
    order.sort_by_key(|&i| files[i].path.to_lowercase());
    order
        .into_iter()
        .map(|i| file_row(files, i, 0, split(&files[i].path).0))
        .collect()
}

/// Folders first, with chains of single folders joined into one row.
pub(super) fn folders(files: &[Change], closed: &HashSet<String>) -> Vec<Row> {
    let mut root = Folder::default();
    for (at, file) in files.iter().enumerate() {
        let mut dir = &mut root;
        for part in split(&file.path).0.split('/').filter(|p| !p.is_empty()) {
            dir = dir.dirs.entry(part.to_owned()).or_default();
            dir.added += file.added;
            dir.removed += file.removed;
        }
        dir.files.push(at);
    }
    let mut out = Vec::new();
    walk(&root, "", 0, files, closed, &mut out);
    out
}

fn walk(
    dir: &Folder,
    prefix: &str,
    depth: usize,
    files: &[Change],
    closed: &HashSet<String>,
    out: &mut Vec<Row>,
) {
    for (name, child) in &dir.dirs {
        let (mut name, mut child) = (name.clone(), child);
        while let (true, Some((next, only))) = (
            child.files.is_empty() && child.dirs.len() == 1,
            child.dirs.first_key_value(),
        ) {
            name = format!("{name}/{next}");
            child = only;
        }
        let id = format!("{prefix}{name}");
        let open = !closed.contains(&id);
        out.push(Row {
            name,
            dir: String::new(),
            depth,
            added: child.added,
            removed: child.removed,
            open,
            file: None,
            id: id.clone(),
        });
        if open {
            walk(child, &format!("{id}/"), depth + 1, files, closed, out);
        }
    }
    let mut own = dir.files.clone();
    own.sort_by_key(|&i| files[i].path.to_lowercase());
    out.extend(own.into_iter().map(|i| file_row(files, i, depth, "")));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_folder_chains_and_hides_closed_folders() {
        let change = |path: &str, added| Change {
            path: path.into(),
            added,
            removed: 1,
            status: 'M',
            staged: false,
        };
        let files = [
            change("z.txt", 1),
            change("a/b/c/x.rs", 2),
            change("a/b/c/d/y.rs", 3),
        ];
        let names = |closed: &HashSet<String>| -> Vec<(String, usize, u64)> {
            let rows = folders(&files, closed);
            rows.into_iter()
                .map(|r| (r.name, r.depth, r.added))
                .collect()
        };
        assert_eq!(
            names(&HashSet::new()),
            [
                ("a/b/c".into(), 0, 5),
                ("d".into(), 1, 3),
                ("y.rs".into(), 2, 3),
                ("x.rs".into(), 1, 2),
                ("z.txt".into(), 0, 1),
            ]
        );
        let closed = HashSet::from(["a/b/c".to_owned()]);
        assert_eq!(
            names(&closed),
            [("a/b/c".into(), 0, 5), ("z.txt".into(), 0, 1)]
        );
        let list = flat(&files);
        assert_eq!(
            (list[0].name.as_str(), list[0].dir.as_str()),
            ("y.rs", "a/b/c/d")
        );
    }

    #[test]
    fn very_deep_paths_do_not_overflow() {
        let path = format!("{}f", "d/".repeat(2_000));
        let file = Change {
            path,
            added: 1,
            removed: 0,
            status: 'A',
            staged: false,
        };
        assert_eq!(folders(&[file], &HashSet::new()).len(), 2);
    }
}
