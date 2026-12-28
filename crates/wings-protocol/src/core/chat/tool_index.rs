//! Where a chat's tool rows are, so an event finds its row without a scan.
use std::collections::{BTreeSet, HashMap};

use super::Row;

#[derive(Default)]
pub(super) struct ToolIndex {
    pub(super) by_id: HashMap<String, (Option<usize>, usize)>,
    pub(super) streaming: BTreeSet<usize>,
    pub(super) idless: BTreeSet<usize>,
    pub(super) last_user: Option<usize>,
    pub(super) sig: (usize, u64, u64),
    pub(super) dup_streaming: bool,
    pub(super) valid: bool,
}
pub(super) fn row_sig(r: &[Row]) -> (usize, u64, u64) {
    let key = |x: Option<&Row>| x.map_or(0, |row| row.key);
    (r.len(), key(r.first()), key(r.last()))
}
impl ToolIndex {
    pub(super) fn clear_streaming(&mut self) {
        self.streaming.clear();
        self.idless.clear();
        self.dup_streaming = false;
    }
    pub(super) fn on_push(&mut self, rows: &[Row], idx: usize) {
        if !self.valid {
            return;
        }
        if self.sig != row_sig(&rows[..idx]) {
            self.valid = false;
            return;
        }
        if rows[idx].role == "user" {
            self.last_user = Some(idx);
        }
        self.sig = row_sig(rows);
    }
    pub(super) fn last_streaming<'a>(&mut self, rows: &'a [Row]) -> Option<&'a Row> {
        while let Some(&i) = self.streaming.last() {
            if rows.get(i).is_some_and(|r| r.role == "tool" && r.streaming) {
                return rows.get(i);
            }
            self.streaming.remove(&i);
            self.idless.remove(&i);
        }
        None
    }
}
