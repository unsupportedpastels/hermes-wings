//! A page that starts inside the running turn, after a connection gap that could not be replayed.
//!
//! The rows seen live are the longer and better copy: they reach back to the prompt and hold times
//! the gateway does not store. So they stay, and the page only fills in what was missed. The older
//! pages keep their place in front, and whoever reads far up in the turn stays there.
use super::merge::row_tool_call_id;
use super::*;

/// Whether `stored` is the finished text of `live`.
fn continues(live: &Row, stored: &Row) -> bool {
    let seen = live.text.trim();
    live.role == stored.role && !seen.is_empty() && stored.text.trim().starts_with(seen)
}

impl Chat {
    fn insert_row(&mut self, at: usize, row: Row) {
        for index in [&mut self.stream, &mut self.reasoning, &mut self.active_user] {
            *index = index.map(|i| i + usize::from(i >= at));
        }
        self.rows.insert(at, row);
    }

    /// Puts the page's copy of row `at` there. It stays the same row on screen.
    fn finish_row(&mut self, at: usize, mut stored: Row) {
        merge::take_over(&self.rows[at], &mut stored);
        self.rows[at] = stored;
    }
}

/// Where a row that was at an index before anything was put in is now.
struct Moved(Vec<usize>);

impl Moved {
    fn now(&self, before: usize) -> usize {
        before + self.0.iter().filter(|&&at| at <= before).count()
    }
}

/// Adds to the running turn what only `page` has. `false`, and nothing changed, when the page is
/// not wholly inside the turn or does not start at a call that is on screen.
pub(super) fn fill_running_turn(chat: &mut Chat, page: &[Row]) -> bool {
    let starts = |r: &Row| Chat::is_turn_start(r) || r.display_kind.is_some();
    if !chat.busy || page.iter().any(starts) {
        return false;
    }
    let queued = |r: &Row| r.durable.is_none() && !r.submission_ids.is_empty();
    let start = chat.active_user;
    let start = start.or_else(|| chat.rows.iter().rposition(|r| starts(r) && !queued(r)));
    let turn = start.map_or(0, |i| i + 1);
    // Where each page row is on screen, by its call or its stored id.
    let (mut calls, mut ids) = (HashMap::new(), HashMap::new());
    for (at, row) in chat.rows.iter().enumerate().skip(turn) {
        if let Some(id) = row_tool_call_id(row).filter(|_| row.role == "tool") {
            calls.insert(id.to_owned(), at);
        } else if let Some(id) = row.durable {
            ids.insert((id, row.role), at);
        }
    }
    let shown = |row: &Row| match row_tool_call_id(row).filter(|_| row.role == "tool") {
        Some(id) => calls.get(id).copied(),
        None => ids.get(&(row.durable?, row.role)).copied(),
    };
    let places: Vec<_> = page.iter().map(shown).collect();
    let Some(first) = page.iter().position(|r| r.role == "tool") else {
        return false;
    };
    if places[first].is_none() {
        return false;
    }
    let (mut moved, mut next) = (Moved(Vec::new()), first);
    while let Some(place) = places.get(next).copied().flatten() {
        let at = moved.now(place);
        let tool = chat.rows[at].tool.as_ref();
        if page[next].paired && tool.is_some_and(|t| t.result_json.is_none()) {
            chat.finish_row(at, page[next].clone());
        }
        let run = next + 1;
        let known = (run..page.len()).find(|&i| places[i].is_some());
        next = known.unwrap_or(page.len());
        // Both neighbors were seen live, and no call between them was missed: nothing was.
        if known.is_some() && page[run..next].iter().all(|r| r.role != "tool") {
            continue;
        }
        // The missed rows go in behind the one they follow in the page.
        let end = known
            .and_then(|i| places[i])
            .unwrap_or(chat.rows.len() - moved.0.len());
        let mut before = place + 1;
        for stored in &page[run..next] {
            let live = (before..end).find(|&i| {
                let row = &chat.rows[moved.now(i)];
                row.durable.is_none() && continues(row, stored)
            });
            if let Some(i) = live {
                let at = moved.now(i);
                let open = [chat.stream, chat.reasoning].contains(&Some(at));
                if !open && chat.rows[at].text.trim() != stored.text.trim() {
                    chat.finish_row(at, stored.clone());
                }
                before = i + 1;
            } else if stored.role != "assistant" || chat.stream.is_none() {
                // Otherwise its text is still being written below.
                chat.insert_row(moved.now(before), stored.clone());
                moved.0.push(before);
            }
        }
    }
    chat.rows_replaced();
    true
}
