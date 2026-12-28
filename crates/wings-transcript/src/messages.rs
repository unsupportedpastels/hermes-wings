//! The messages of a chat, with a note of where they last changed.
//!
//! What is worked out per row (plan, height, position) is kept between frames and redone from the
//! first changed row on. Any plain edit counts as a change of the whole list.

use std::collections::VecDeque;
use std::ops::{Deref, DerefMut, Range};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::model::TranscriptMessage;

/// Edit runs remembered; a reader further behind starts over.
const MAX_EDITS: usize = 16;

/// Every revision in `first..=last` preceded an edit starting at `from`.
#[derive(Clone, Debug)]
struct EditRun {
    first: u64,
    last: u64,
    from: usize,
}

impl EditRun {
    fn contains(&self, revision: u64) -> bool {
        (self.first..=self.last).contains(&revision)
    }
}

/// One prefix splice. `kept` is in the new list, `before` names its actual parent.
#[derive(Clone, Debug)]
struct Shift {
    before: u64,
    by: usize,
    kept: Range<usize>,
}

/// A list of messages that knows its own revision.
#[derive(Clone, Debug, Default)]
pub struct Messages {
    list: Vec<TranscriptMessage>,
    revision: u64,
    edits: VecDeque<EditRun>,
    shifted: Option<Shift>,
}

fn next_revision() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl Messages {
    /// Names this content; equal revisions mean equal messages.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// The first row that may differ from `revision`, or `None` when nothing does.
    pub fn changed_since(&self, revision: u64) -> Option<usize> {
        if revision == self.revision {
            return None;
        }
        let mut changed = usize::MAX;
        for run in self.edits.iter().rev() {
            changed = changed.min(run.from);
            if run.contains(revision) {
                return Some(changed);
            }
        }
        Some(0)
    }

    fn note(&mut self, from: usize) {
        if let Some(shift) = &mut self.shifted {
            shift.kept.end = shift.kept.end.min(from);
        }
        // Streaming can rewrite the same row many times between paints. Never
        // bridge a gap: an intervening revision can belong to a different clone.
        if let Some(run) = self.edits.back_mut()
            && run.from == from
            && run.last.checked_add(1) == Some(self.revision)
        {
            run.last = self.revision;
        } else {
            if self.edits.len() >= MAX_EDITS {
                self.edits.pop_front();
            }
            self.edits.push_back(EditRun {
                first: self.revision,
                last: self.revision,
                from,
            });
        }
        self.revision = next_revision();
    }

    /// The list, for an edit that leaves the rows before `from` as they are.
    pub fn edit_from(&mut self, from: usize) -> &mut Vec<TranscriptMessage> {
        self.note(from);
        &mut self.list
    }

    /// Replace the incomplete leading turn and move the rest of the list intact.
    /// Ordinary change readers still see an edit at zero.
    pub fn replace_head(&mut self, removed: usize, head: Vec<TranscriptMessage>) {
        let before = self.revision;
        let start = head.len();
        self.edit_from(0).splice(..removed, head);
        self.shifted = start.checked_sub(removed).map(|by| Shift {
            before,
            by,
            kept: start..self.list.len(),
        });
    }

    /// Only the range left intact since that exact splice, while still in the journal.
    pub(crate) fn shifted_from(&self, before: u64, by: usize) -> Option<Range<usize>> {
        let shift = self.shifted.as_ref()?;
        (shift.before == before
            && shift.by == by
            && !shift.kept.is_empty()
            && self.edits.iter().rev().any(|run| run.contains(before)))
        .then(|| shift.kept.clone())
    }

    /// Like `update`, but the edit must report **every** changed index. A pass
    /// touching both ends can then preserve the unchanged middle after a splice.
    pub fn update_rows(
        &mut self,
        edit: impl FnOnce(&mut [TranscriptMessage], &mut dyn FnMut(usize)),
    ) -> bool {
        let mut shifted = self.shifted.take();
        let changed = self.update(|messages| {
            let mut first = usize::MAX;
            edit(messages, &mut |i| {
                first = first.min(i);
                if shifted.as_ref().is_some_and(|s| s.kept.contains(&i)) {
                    shifted = None;
                }
            });
            (first != usize::MAX).then_some(first)
        });
        self.shifted = shifted;
        changed
    }

    /// Runs an edit that reports the first row it changed, if any.
    pub fn update(&mut self, edit: impl FnOnce(&mut [TranscriptMessage]) -> Option<usize>) -> bool {
        let changed = edit(&mut self.list);
        if let Some(from) = changed {
            self.note(from);
        }
        changed.is_some()
    }
}

impl Deref for Messages {
    type Target = Vec<TranscriptMessage>;
    fn deref(&self) -> &Self::Target {
        &self.list
    }
}

impl DerefMut for Messages {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.edit_from(0)
    }
}

impl From<Vec<TranscriptMessage>> for Messages {
    fn from(list: Vec<TranscriptMessage>) -> Self {
        Self {
            list,
            revision: next_revision(),
            edits: VecDeque::new(),
            shifted: None,
        }
    }
}

impl FromIterator<TranscriptMessage> for Messages {
    fn from_iter<I: IntoIterator<Item = TranscriptMessage>>(iter: I) -> Self {
        iter.into_iter().collect::<Vec<_>>().into()
    }
}

impl PartialEq for Messages {
    fn eq(&self, other: &Self) -> bool {
        self.list == other.list
    }
}

impl<'a> IntoIterator for &'a Messages {
    type Item = &'a TranscriptMessage;
    type IntoIter = std::slice::Iter<'a, TranscriptMessage>;
    fn into_iter(self) -> Self::IntoIter {
        self.list.iter()
    }
}

impl<'a> IntoIterator for &'a mut Messages {
    type Item = &'a mut TranscriptMessage;
    type IntoIter = std::slice::IterMut<'a, TranscriptMessage>;
    fn into_iter(self) -> Self::IntoIter {
        self.edit_from(0).iter_mut()
    }
}

impl IntoIterator for Messages {
    type Item = TranscriptMessage;
    type IntoIter = std::vec::IntoIter<TranscriptMessage>;
    fn into_iter(self) -> Self::IntoIter {
        self.list.into_iter()
    }
}

#[test]
fn a_shift_belongs_only_to_the_actual_splice_parent() {
    let mut rows = Messages::from(vec![TranscriptMessage::default(); 10]);
    rows[0].content.push('a');
    let before = rows.revision();
    rows[0].content.push('b');
    let parent = rows.revision();
    let mut peer = rows.clone();
    peer[0].content.push('c');
    rows.replace_head(1, vec![TranscriptMessage::default(); 4]);
    rows.update_rows(|messages, changed| {
        messages[0].content.push('d');
        changed(0);
    });
    rows.edit_from(11).truncate(11);
    assert_eq!(rows.changed_since(parent), Some(0));
    assert_eq!(rows.shifted_from(parent, 3), Some(4..11));
    assert_eq!(rows.shifted_from(before, 3), None);
    assert_eq!(rows.shifted_from(peer.revision(), 3), None);
    assert_eq!(rows.shifted_from(parent, 4), None);
    // Alternating positions exhaust runs, not merely individual revisions.
    for i in 0..MAX_EDITS {
        rows.edit_from(9 + i % 2);
    }
    assert_eq!(rows.shifted_from(parent, 3), None);
}

#[cfg(test)]
#[path = "messages_tests.rs"]
mod tests;
