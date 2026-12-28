//! What the view works out for every row, kept between frames.
//!
//! Working it out reads the whole chat, so it is redone only from the turn before the first
//! changed row.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use crate::cards::{ToolDrawerPrefs, tool_drawer_prefs};
use crate::messages::Messages;
use crate::model::{MessageRole, TranscriptMessage};
use crate::timeline_data::{TimelineEntry, timeline_entry};
use crate::turn_layout::{RowPlan, plan_rows, rows_behind};
use crate::view::message_below_weights;
use crate::windowing::compute_row_layout_meta;
use crate::work_runs::{WorkRun, work_runs};

/// Chats kept at once: one per window showing one, with room for a switch.
const MAX_CHATS: usize = 4;

/// The results of one chat, brought up to date in place.
pub(crate) type Shared = Rc<RefCell<RowFacts>>;

/// Per-row results, in row order.
#[derive(Default)]
pub(crate) struct RowFacts {
    pub(crate) runs: Vec<WorkRun>,
    pub(crate) plans: Vec<RowPlan>,
    /// What each row adds to the count of messages below.
    pub(crate) below: Vec<usize>,
    /// Elements each row puts into the column.
    pub(crate) children: Vec<u8>,
    /// [`Self::below`] with the rows folded behind its `Worked` lines added to it.
    pub(crate) weights: Vec<usize>,
    /// Gap above the row's first element.
    pub(crate) tops: Vec<f32>,
    /// The prompts on the timeline.
    pub(crate) timeline: Vec<TimelineEntry>,
    /// Row numbers by message ID; the first row wins.
    index: HashMap<String, usize>,
    ids: Vec<String>,
    /// Elements the whole chat would put into the column.
    pub(crate) all_children: usize,
}

impl RowFacts {
    /// Build a new snapshot; a mounted frame may still own the old one. Only
    /// whole replies between two unchanged prompts have the same context.
    fn after_prepend(&self, messages: &Messages, parent: u64) -> Option<Self> {
        let len = messages.len();
        let by = len.checked_sub(self.plans.len())?;
        let kept = messages.shifted_from(parent, by)?;
        if by == 0 || messages[kept.start].role != MessageRole::User {
            return None;
        }
        // Use the prior timeline to find the last intact prompt without walking
        // a potentially long turn. Missing ticks only shorten the reusable part.
        let ticks = self
            .timeline
            .partition_point(|e| e.message_index < kept.end - by);
        let last = self.timeline[..ticks].last()?.message_index + by;
        let head = kept.start + 1;
        if last <= head {
            return None;
        }
        let old = head - by..last + 1 - by;
        // Work runs are ordered and carry absolute row offsets. Copy only plain
        // turns: a run wholly in the tail will be rebuilt from the last prompt.
        if self.runs.first().is_some_and(|run| run.turn.0 < old.end) {
            return None;
        }
        let mut out = Self {
            plans: Vec::with_capacity(len),
            children: Vec::with_capacity(len),
            weights: Vec::with_capacity(len),
            tops: Vec::with_capacity(len),
            below: Vec::with_capacity(len),
            ..Self::default()
        };
        // Recompute through the seam prompt: its preceding gap can change.
        out.extend(&messages[..head], 0, 0);
        out.plans.extend_from_slice(&self.plans[old.clone()]);
        out.children.extend_from_slice(&self.children[old.clone()]);
        out.weights.extend_from_slice(&self.weights[old.clone()]);
        out.tops.extend_from_slice(&self.tops[old.clone()]);
        out.below.extend_from_slice(&self.below[old.clone()]);
        // Without runs every row contributes one child. Preserve first-ID-wins
        // even when the new page introduces a duplicate or an empty ID.
        out.all_children += old.len();
        let first = self
            .timeline
            .partition_point(|e| e.message_index < old.start);
        // Grow ticks and IDs one at a time, as on a cold build. Reserving just
        // the copied span can double its capacity on the very next tail push.
        for entry in &self.timeline[first..ticks] {
            out.timeline.push(TimelineEntry {
                message_index: entry.message_index + by,
                ..entry.clone()
            });
        }
        for id in &self.ids[old] {
            out.add_id(id);
        }
        // The last prompt supplies context for its possibly edited reply.
        out.extend(messages, last, last + 1);
        Some(out)
    }

    fn add_id(&mut self, id: &str) {
        if !id.is_empty() {
            self.index.entry(id.to_owned()).or_insert(self.ids.len());
        }
        self.ids.push(id.to_owned());
    }

    /// Keeps the rows before `at`, which starts a turn.
    fn truncate(&mut self, at: usize) {
        self.runs
            .truncate(self.runs.partition_point(|r| r.start < at));
        let entries = &self.timeline;
        let kept = entries.partition_point(|e| e.message_index < at);
        self.timeline.truncate(kept);
        self.plans.truncate(at);
        self.below.truncate(at);
        // Don't recount the unchanged prefix on every live update.
        self.all_children -= self.children.drain(at..).map(usize::from).sum::<usize>();
        self.weights.truncate(at);
        self.tops.truncate(at);
        for id in self.ids.drain(at.min(self.ids.len())..) {
            if self.index.get(&id).is_some_and(|row| *row >= at) {
                self.index.remove(&id);
            }
        }
    }

    /// Adds the rows of `messages` from `at` on. Reading starts at `from`, one turn earlier,
    /// because a row looks back as far as its turn.
    fn extend(&mut self, messages: &[TranscriptMessage], from: usize, at: usize) {
        let (part, skip) = (&messages[from..], at - from);
        wings_ui::work::count(|w| w.rows_planned += part.len() as u64);
        let runs = work_runs(part);
        let plans = plan_rows(part, &runs);
        let below = message_below_weights(part);
        let (children, weights, tops) = compute_row_layout_meta(&below, &plans);
        self.all_children += children[skip..]
            .iter()
            .map(|&n| usize::from(n))
            .sum::<usize>();
        self.children.extend_from_slice(&children[skip..]);
        self.weights.extend_from_slice(&weights[skip..]);
        self.tops.extend_from_slice(&tops[skip..]);
        self.below.extend_from_slice(&below[skip..]);
        self.plans.extend(plans[skip..].iter().map(|p| RowPlan {
            summary: p.summary.map(|(run, top)| (run.shifted(from), top)),
            behind: if p.behind > 0 { p.behind + from } else { 0 },
            ..*p
        }));
        let runs = runs.into_iter().filter(|r| r.start >= skip);
        self.runs.extend(runs.map(|r| r.shifted(from)));
        for (row, message) in messages.iter().enumerate().skip(at) {
            self.timeline.extend(timeline_entry(row, message));
            self.add_id(&message.id);
        }
    }

    /// The IDs of the messages each element of the column stands for, top to bottom.
    pub(crate) fn child_ids(&self) -> impl Iterator<Item = Vec<&String>> {
        let id = |row: usize| Some(&self.ids[row]).filter(|id| !id.is_empty());
        self.plans.iter().enumerate().flat_map(move |(row, plan)| {
            // A `Worked` line stands for the rows behind it, wherever it is drawn.
            let behind: Vec<&String> = rows_behind(&self.plans, row).filter_map(id).collect();
            let (above, inside) = if plan.inside {
                (Vec::new(), behind)
            } else {
                (behind, Vec::new())
            };
            let above = plan.summary.is_some().then_some(above);
            let own = plan.shown.then(|| id(row).into_iter().chain(inside));
            above.into_iter().chain(own.map(Iterator::collect))
        })
    }

    /// The row showing message `id`.
    pub(crate) fn row_of(&self, id: &str) -> Option<usize> {
        self.index.get(id).copied()
    }

    /// The message with the line that `row`, which shows nothing, is behind.
    pub(crate) fn line_row(&self, row: usize) -> Option<usize> {
        let next = self.runs.partition_point(|r| r.start <= row);
        let run = self.runs.get(next.checked_sub(1)?)?;
        (row < run.until).then_some(run.start)
    }
}

struct Kept {
    revision: u64,
    /// Whether an edit is open, which the preferences decide, sets the gaps.
    prefs: ToolDrawerPrefs,
    facts: Shared,
}

thread_local! {
    static KEPT: RefCell<Vec<Kept>> = const { RefCell::new(Vec::new()) };
}

/// The last prompt before `row`, where a turn starts.
pub(crate) fn turn_before(messages: &[TranscriptMessage], row: usize) -> usize {
    let mut before = messages[..row.min(messages.len())].iter();
    let found = before.rposition(|m| m.role == MessageRole::User);
    found.unwrap_or(0)
}

/// The per-row results for `messages`.
pub(crate) fn of(messages: &Messages) -> Shared {
    let prefs = tool_drawer_prefs();
    KEPT.with_borrow_mut(|kept| {
        let same = |k: &Kept| {
            if k.prefs == prefs {
                messages.changed_since(k.revision).unwrap_or(usize::MAX)
            } else {
                0
            }
        };
        let best = (0..kept.len()).max_by_key(|&i| same(&kept[i]));
        if let Some(best) = best.filter(|&i| same(&kept[i]) > 0) {
            let mut found = kept.remove(best);
            if let Some(changed) = messages.changed_since(found.revision) {
                let at = turn_before(messages, changed);
                let from = turn_before(messages, at);
                let mut facts = found.facts.borrow_mut();
                facts.truncate(at);
                facts.extend(messages, from, at);
                found.revision = messages.revision();
            }
            let facts = Rc::clone(&found.facts);
            kept.push(found);
            return facts;
        }
        let shifted = kept
            .iter()
            .rev()
            .filter(|k| k.prefs == prefs)
            .find_map(|k| {
                k.facts
                    .try_borrow()
                    .ok()?
                    .after_prepend(messages, k.revision)
            });
        let facts = shifted.unwrap_or_else(|| {
            let mut facts = RowFacts::default();
            facts.extend(messages, 0, 0);
            facts
        });
        if kept.len() >= MAX_CHATS {
            kept.remove(0);
        }
        let facts = Rc::new(RefCell::new(facts));
        kept.push(Kept {
            revision: messages.revision(),
            prefs,
            facts: Rc::clone(&facts),
        });
        facts
    })
}

/// First row whose looks may differ from those at `revision`, one turn early.
pub(crate) fn redo_from(messages: &Messages, revision: u64) -> usize {
    let changed = messages.changed_since(revision);
    changed.map_or(messages.len(), |row| turn_before(messages, row))
}

/// The timeline ticks of a chat, shared with the frame that draws them.
pub struct TimelineEntries(Shared);

impl TimelineEntries {
    pub fn of(messages: &Messages) -> Self {
        Self(of(messages))
    }

    pub fn len(&self) -> usize {
        self.0.borrow().timeline.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn with<R>(&self, read: impl FnOnce(&[TimelineEntry]) -> R) -> R {
        read(&self.0.borrow().timeline)
    }
}

#[cfg(test)]
#[path = "row_facts_tests.rs"]
mod tests;
