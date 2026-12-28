//! Deduplicate optimistic user rows (including mid-turn `session.steer` and
//! `session.redirect` bubbles) against durable rows carrying matching
//! `display_metadata.submission_id` / `submission_ids` (`23cac18d0b`,
//! `06687ef7f8`, `383114b684`).

use super::*;
use std::collections::HashSet;

pub(super) fn stored_submission_ids(rows: &[Row]) -> HashSet<&str> {
    let mut out = HashSet::new();
    for r in rows {
        if r.role == "user" && r.durable.is_some() {
            out.extend(r.submission_ids.iter().map(String::as_str));
        }
    }
    out
}

pub(super) fn is_stored_optimistic_user(row: &Row, stored: &HashSet<&str>) -> bool {
    row.role == "user"
        && row.durable.is_none()
        && row
            .submission_ids
            .iter()
            .any(|id| stored.contains(id.as_str()))
}

pub(super) fn drop_stored_optimistic_in_chat(
    chat: &mut Chat,
    start: usize,
    stored: &HashSet<&str>,
) -> Vec<usize> {
    if stored.is_empty() || start >= chat.rows.len() {
        return Vec::new();
    }
    let indices: Vec<usize> = chat.rows[start..]
        .iter()
        .enumerate()
        .filter_map(|(off, r)| is_stored_optimistic_user(r, stored).then_some(start + off))
        .collect();
    merge::remove_rows_batch(chat, indices.clone());
    indices
}

pub(super) fn drop_stored_optimistic_from_page(
    chat: &mut Chat,
    start: usize,
    page_rows: &[Row],
) -> Vec<usize> {
    let stored = stored_submission_ids(page_rows);
    drop_stored_optimistic_in_chat(chat, start, &stored)
}

pub(super) fn drop_stored_optimistic_self(chat: &mut Chat) -> usize {
    let stored: HashSet<String> = chat
        .rows
        .iter()
        .filter(|r| r.role == "user" && r.durable.is_some())
        .flat_map(|r| r.submission_ids.iter().cloned())
        .collect();
    if stored.is_empty() {
        return 0;
    }
    let refs: HashSet<&str> = stored.iter().map(String::as_str).collect();
    drop_stored_optimistic_in_chat(chat, 0, &refs).len()
}
