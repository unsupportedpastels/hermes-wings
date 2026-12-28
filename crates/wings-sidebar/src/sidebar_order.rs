//! Orders the user gave projects, chats and pins, keyed by owning agent.
//!
//! Mirrors main's `portal-agent-order.ts`: ranked entries first, the rest in arrival order.

use std::collections::HashMap;

use crate::project_model::{ProjectOwner, ProjectRowModel};
use crate::state::SidebarState;

/// Entries kept per agent, so a long-lived install cannot grow the preference file.
pub const MAX_ORDER_ENTRIES: usize = 500;
/// Agents kept.
pub const MAX_ORDER_OWNERS: usize = 200;

/// Key of one agent on one machine.
pub fn owner_key(connection_id: Option<&str>, profile: &str) -> String {
    let machine = connection_id.map(str::trim).filter(|c| !c.is_empty());
    let profile = Some(profile.trim()).filter(|p| !p.is_empty());
    format!(
        "{}::{}",
        machine.unwrap_or("local"),
        profile.unwrap_or("default")
    )
}

/// Key of the agent owning `owner`, whose missing machine is the connected one.
pub fn project_owner_key(owner: &ProjectOwner, connected: Option<&str>) -> String {
    owner_key(owner.connection_id.as_deref().or(connected), &owner.profile)
}

/// Positions of `ids` after applying `order`: ranked ones first, the rest as they came.
pub(crate) fn ordered_positions<'a>(
    ids: impl Iterator<Item = &'a str>,
    order: Option<&[String]>,
) -> Vec<usize> {
    let ids: Vec<&str> = ids.collect();
    let mut at: Vec<usize> = (0..ids.len()).collect();
    if let Some(order) = order.filter(|o| !o.is_empty()) {
        let mut rank: HashMap<&str, usize> = HashMap::with_capacity(order.len());
        for (i, id) in order.iter().enumerate() {
            rank.entry(id.as_str()).or_insert(i);
        }
        at.sort_by_key(|&i| rank.get(ids[i]).copied().unwrap_or(usize::MAX));
    }
    at
}

/// Moves `id` to `onto`'s place in `visible`, or `None` when nothing changes.
pub fn moved_onto(visible: &[String], id: &str, onto: &str) -> Option<Vec<String>> {
    let from = visible.iter().position(|v| v == id)?;
    let to = visible.iter().position(|v| v == onto)?;
    if from == to {
        return None;
    }
    let mut next = visible.to_vec();
    let item = next.remove(from);
    next.insert(to, item);
    Some(next)
}

/// Moves `id` one place, or `None` at the end of the list.
pub fn nudged(visible: &[String], id: &str, up: bool) -> Option<Vec<String>> {
    let from = visible.iter().position(|v| v == id)?;
    let to = if up {
        from.checked_sub(1)?
    } else {
        Some(from + 1).filter(|&t| t < visible.len())?
    };
    let mut next = visible.to_vec();
    next.swap(from, to);
    Some(next)
}

/// Writes a new order of the `visible` ids back, leaving hidden ids where they were.
pub fn merge_visible(current: &[String], next_visible: &[String]) -> Vec<String> {
    let mut all = current.to_vec();
    all.extend(
        next_visible
            .iter()
            .filter(|id| !current.contains(id))
            .cloned(),
    );
    let mut next = next_visible.iter();
    let merged: Vec<String> = all
        .into_iter()
        .map(|id| {
            if next_visible.contains(&id) {
                next.next().cloned().unwrap_or(id)
            } else {
                id
            }
        })
        .collect();
    merged.into_iter().take(MAX_ORDER_ENTRIES).collect()
}

/// `projects` ids in their current order.
pub fn visible_project_ids(projects: &[ProjectRowModel], order: Option<&[String]>) -> Vec<String> {
    ordered_positions(projects.iter().map(|p| p.id.as_str()), order)
        .into_iter()
        .map(|i| projects[i].id.clone())
        .collect()
}

impl SidebarState {
    /// Saved project order of the connected machine's agent `profile`.
    pub(crate) fn project_order(&self, profile: &str) -> Option<&[String]> {
        let key = owner_key(self.connection_id.as_deref(), profile);
        self.layout.projects.get(&key).map(Vec::as_slice)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(raw: &str) -> Vec<String> {
        raw.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn ranked_entries_lead_and_new_ones_keep_arrival_order() {
        let order = ids("c a");
        let at = ordered_positions(["a", "b", "c", "d"].into_iter(), Some(&order));
        assert_eq!(at, [2, 0, 1, 3]);
        assert_eq!(ordered_positions(["a", "b"].into_iter(), None), [0, 1]);
    }

    #[test]
    fn moves_stop_at_the_ends_and_keep_hidden_entries_in_place() {
        let list = ids("a b c");
        assert_eq!(moved_onto(&list, "a", "c"), Some(ids("b c a")));
        assert_eq!(moved_onto(&list, "c", "a"), Some(ids("c a b")));
        assert_eq!(moved_onto(&list, "a", "a"), None);
        assert_eq!(nudged(&list, "a", true), None);
        assert_eq!(nudged(&list, "c", false), None);
        assert_eq!(nudged(&list, "b", true), Some(ids("b a c")));
        assert_eq!(
            merge_visible(&ids("a hidden b"), &ids("b a")),
            ids("b hidden a")
        );
        assert_eq!(merge_visible(&[], &ids("b a")), ids("b a"));
    }

    #[test]
    fn one_id_on_two_machines_or_agents_has_separate_orders() {
        let keys = [
            owner_key(None, "default"),
            owner_key(Some("lab"), "default"),
            owner_key(None, "ops"),
        ];
        assert_eq!(keys, ["local::default", "lab::default", "local::ops"]);
    }
}
