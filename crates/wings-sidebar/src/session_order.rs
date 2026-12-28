//! A chat order chosen by hand (or by a plugin), as in Desktop's `sidebar/order.ts`.

use crate::model::ChatRowModel;

fn position(row: &ChatRowModel, order: &[String], unknown: usize) -> usize {
    let at = order.iter().position(|id| row.matches_stored_id(id));
    // Archived chats stay below the others.
    let place = at.map_or(unknown, |at| at + 1);
    if row.archived { usize::MAX } else { place }
}

/// Moves `items` into `order`. Those it does not name go to `unknown`: 0 first, `MAX` last.
pub(crate) fn apply<T>(
    items: &mut [T],
    order: &[String],
    unknown: usize,
    row: impl Fn(&T) -> &ChatRowModel,
) {
    if !order.is_empty() {
        items.sort_by_cached_key(|item| position(row(item), order, unknown));
    }
}

/// The pinned chats after moving `ids`: they trade places among themselves and every other pin
/// stays where it is (`setPinnedSessionOrder`).
pub fn swap_pinned(shown: &[ChatRowModel], order: &[String], ids: &[String]) -> Vec<String> {
    let mut rows: Vec<&ChatRowModel> = shown.iter().collect();
    apply(&mut rows, order, usize::MAX, |row| row);
    let wanted = |row: &ChatRowModel| ids.iter().any(|id| row.matches_stored_id(id));
    let mut moving = ids
        .iter()
        .filter_map(|id| rows.iter().copied().find(|row| row.matches_stored_id(id)));
    let mut next = Vec::with_capacity(rows.len());
    for row in &rows {
        let put = if wanted(row) { moving.next() } else { None };
        next.push(durable(put.unwrap_or(row)).to_owned());
    }
    let mut seen = std::collections::HashSet::new();
    next.retain(|id| seen.insert(id.clone()));
    next
}

/// The pinned chats with `id` moved to `index`.
pub fn insert_pinned(
    shown: &[ChatRowModel],
    order: &[String],
    id: &str,
    index: usize,
) -> Vec<String> {
    let known = shown.iter().find(|row| row.matches_stored_id(id));
    let id = known.map_or(id, durable).to_owned();
    let mut next = swap_pinned(shown, order, &[]);
    next.retain(|other| *other != id);
    next.insert(index.min(next.len()), id);
    next
}

fn durable(row: &ChatRowModel) -> &str {
    crate::state::session_colors::durable_session_id(row)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(ids: &[&str]) -> Vec<ChatRowModel> {
        let row = |id: &&str| ChatRowModel {
            id: format!("live-{id}"),
            lineage_root_id: Some((*id).to_owned()),
            ..ChatRowModel::default()
        };
        ids.iter().map(row).collect()
    }

    fn names(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|id| (*id).to_owned()).collect()
    }

    fn sorted(ids: &[&str], order: &[&str], unknown: usize) -> Vec<String> {
        let mut rows = rows(ids);
        apply(&mut rows, &names(order), unknown, |row| row);
        rows.iter().map(|row| durable(row).to_owned()).collect()
    }

    #[test]
    fn new_chats_stay_on_top_and_new_pins_go_last() {
        assert_eq!(
            sorted(&["new", "a", "b"], &["b", "a"], 0),
            ["new", "b", "a"]
        );
        assert_eq!(
            sorted(&["new", "a", "b"], &["b", "a"], usize::MAX),
            ["b", "a", "new"]
        );
        assert_eq!(sorted(&["a", "b"], &[], 0), ["a", "b"]);
    }

    #[test]
    fn pins_trade_places_and_the_rest_stays() {
        let shown = rows(&["a", "b", "c", "d"]);
        let next = swap_pinned(&shown, &[], &names(&["d", "gone", "a"]));
        assert_eq!(next, ["d", "b", "c", "a"]);
        assert_eq!(insert_pinned(&shown, &next, "c", 0), ["c", "d", "b", "a"]);
        assert_eq!(
            insert_pinned(&shown, &[], "new", 9),
            ["a", "b", "c", "d", "new"]
        );
    }
}
