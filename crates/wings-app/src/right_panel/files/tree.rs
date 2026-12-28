//! Flattens the loaded folders into the rows on screen.

use super::FilesState;
use super::api::{Entry, display_text};

const MAX_NAME_CHARS: usize = 512;

impl Entry {
    /// The name with control characters made visible.
    pub(crate) fn label(&self) -> String {
        display_text(&self.name, MAX_NAME_CHARS)
    }
}

/// One visible row of the tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Row {
    pub(super) entry: Entry,
    pub(super) depth: usize,
    pub(super) open: bool,
    pub(super) loading: bool,
    pub(super) failed: bool,
}

impl FilesState {
    /// Rows from top to bottom, folders open where the user opened them.
    pub(super) fn rows(&self) -> Vec<Row> {
        let mut out = Vec::new();
        let mut stack: Vec<(&Entry, usize)> = Vec::new();
        if let Some(Ok(top)) = self.listings.get(&self.root) {
            stack.extend(top.iter().rev().map(|e| (e, 0)));
        }
        while let Some((entry, depth)) = stack.pop() {
            let open = entry.is_dir && self.open.contains(&entry.path);
            let listing = self.listings.get(&entry.path).filter(|_| open);
            out.push(Row {
                entry: entry.clone(),
                depth,
                open,
                loading: open && listing.is_none(),
                failed: matches!(listing, Some(Err(_))),
            });
            if let Some(Ok(children)) = listing {
                stack.extend(children.iter().rev().map(|e| (e, depth + 1)));
            }
        }
        out
    }

    /// Search results when a search is running, otherwise the tree.
    pub(super) fn visible_rows(&self) -> Vec<Row> {
        let Some(search) = self.search.as_ref().filter(|q| !q.query.is_empty()) else {
            return self.rows();
        };
        let hits = search.hits.as_deref().unwrap_or_default();
        hits.iter()
            .map(|entry| Row {
                entry: entry.clone(),
                depth: 0,
                open: false,
                loading: false,
                failed: false,
            })
            .collect()
    }
}
