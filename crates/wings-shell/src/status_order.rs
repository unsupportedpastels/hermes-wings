//! The order the user gave the chips of the status bar (`store/statusbar-prefs.ts`,
//! `portal-status-bar.tsx`): moved by dragging or by keyboard, kept as a list of ranks.

use std::collections::{BTreeSet, HashMap};

use crate::model::{ShellState, StatusBarModel};
use crate::plugin_contrib::plugin_status_ids;
use crate::status_bar::{StatusItemSlot, all_chat_status_slots};

/// Every chip the user can move, in the order it ships; the version chips always close the bar.
const SLOTS: [StatusItemSlot; 10] = [
    StatusItemSlot::WorkspaceCwd,
    StatusItemSlot::RunningTimer,
    StatusItemSlot::ContextUsage,
    StatusItemSlot::CacheHitRate,
    StatusItemSlot::PromptCache,
    StatusItemSlot::TokensPerSecond,
    StatusItemSlot::SessionTimer,
    StatusItemSlot::PlanUsage,
    StatusItemSlot::SystemResources,
    StatusItemSlot::ApprovalMode,
];

/// A chip on the move, and the chips on screen in the order they would have if it were dropped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusLift {
    pub id: String,
    pub shown: Vec<String>,
}

/// `ids`, in shipped order, laid out by the saved `order`. One the order has never seen keeps its
/// shipped place; the others fill the remaining places in saved order.
pub fn ordered(ids: &[String], order: &[String]) -> Vec<String> {
    let mut rank: HashMap<&str, usize> = HashMap::new();
    for (at, id) in order.iter().enumerate() {
        rank.entry(id).or_insert(at);
    }
    let known = |id: &&String| rank.contains_key(id.as_str());
    let mut placed: Vec<&String> = ids.iter().filter(known).collect();
    placed.sort_by_key(|id| rank[id.as_str()]);
    let mut placed = placed.into_iter();
    let place = |id: &String| {
        let next = if known(&id) { placed.next() } else { None };
        next.unwrap_or(id).clone()
    };
    ids.iter().map(place).collect()
}

/// What to save after the chips on screen were put in the order `shown`. Hidden `candidates` keep
/// their places, and so does a plugin that is not loaded. In shipped order nothing is saved.
pub fn moved(candidates: &[String], shown: &[String], saved: &[String]) -> Vec<String> {
    let on_screen: BTreeSet<&String> = shown.iter().collect();
    let mut next = shown.iter();
    let place = |id: String| {
        let taken = if on_screen.contains(&id) {
            next.next()
        } else {
            None
        };
        taken.cloned().unwrap_or(id)
    };
    let mut layout: Vec<String> = ordered(candidates, saved).into_iter().map(place).collect();
    if layout == candidates {
        return Vec::new();
    }
    let gone = saved.iter().filter(|id| !candidates.contains(id));
    layout.extend(gone.cloned());
    layout
}

fn candidates(model: &StatusBarModel) -> Vec<String> {
    let slots = SLOTS.iter().map(|slot| slot.id().to_owned());
    slots.chain(plugin_status_ids(model)).collect()
}

/// The movable chips on screen, in the order they are drawn.
pub fn shown(
    model: &StatusBarModel,
    hidden: &BTreeSet<String>,
    order: &[String],
    lift: Option<&StatusLift>,
) -> Vec<String> {
    let slots = all_chat_status_slots(model).into_iter();
    let slots = slots
        .filter(|slot| !hidden.contains(slot.id()))
        .map(|slot| slot.id().to_owned());
    let ids: Vec<String> = slots.chain(plugin_status_ids(model)).collect();
    // A chip that came or went during a move keeps to its own place.
    ordered(&ids, lift.map_or(order, |lift| &lift.shown))
}

impl ShellState {
    pub(crate) fn shown_status_chips(&self) -> Vec<String> {
        let lift = self.status_lift.as_ref();
        shown(
            &self.status_bar,
            &self.hidden_items,
            &self.status_order,
            lift,
        )
    }

    /// Lifts `id` off the bar. Returns `false` for a chip that is not there or cannot move.
    pub fn lift_status_chip(&mut self, id: &str) -> bool {
        self.status_lift = None;
        let shown = self.shown_status_chips();
        if !shown.iter().any(|at| at == id) {
            return false;
        }
        let id = id.to_owned();
        self.status_lift = Some(StatusLift { id, shown });
        true
    }

    /// Carries the lifted chip to the place of `over`.
    pub fn carry_status_chip_to(&mut self, over: &str) -> bool {
        let shown = self.shown_status_chips();
        let to = shown.iter().position(|id| id == over);
        to.is_some_and(|to| self.place_status_chip(shown, to))
    }

    /// Carries the lifted chip `by` places, to the right when positive.
    pub fn carry_status_chip(&mut self, by: isize) -> bool {
        let shown = self.shown_status_chips();
        let lifted = self.status_lift.as_ref().map(|lift| lift.id.as_str());
        let from = shown.iter().position(|id| Some(id.as_str()) == lifted);
        let to = from.and_then(|from| from.checked_add_signed(by));
        to.filter(|to| *to < shown.len())
            .is_some_and(|to| self.place_status_chip(shown, to))
    }

    fn place_status_chip(&mut self, mut shown: Vec<String>, to: usize) -> bool {
        let Some(lift) = &mut self.status_lift else {
            return false;
        };
        let Some(from) = shown.iter().position(|id| *id == lift.id) else {
            return false;
        };
        if from != to {
            let id = shown.remove(from);
            shown.insert(to, id);
        }
        let news = lift.shown != shown;
        lift.shown = shown;
        news
    }

    /// Drops the lifted chip where it is. Returns `true` when the saved order changed.
    pub fn drop_status_chip(&mut self) -> bool {
        let shown = self.shown_status_chips();
        if self.status_lift.take().is_none() {
            return false;
        }
        let next = moved(&candidates(&self.status_bar), &shown, &self.status_order);
        let news = next != self.status_order;
        self.status_order = next;
        news
    }
}

#[cfg(test)]
#[path = "status_order_tests.rs"]
mod tests;
