//! Which command palette rows show, and in what order
//! (`command-palette/index.tsx` `scoreItem`, `rankGroups`).

use crate::model::{CHAT_COMMAND_PREFIX, CommandItem, PalettePage};

/// Grades of a match, best first; the numbers only need to keep main's order.
const EXACT: u8 = 7;
const PREFIX: u8 = 6;
const WORD: u8 = 5;
const WORD_PREFIX: u8 = 4;
const SUBSTRING: u8 = 3;
const SCATTERED: u8 = 2;
const KEYWORD: u8 = 1;

fn score(item: &CommandItem, needle: &str, terms: &[&str]) -> Option<u8> {
    let label = item.label.to_lowercase();
    let in_label = |term: &&str| label.contains(*term);
    if !terms.iter().all(in_label) {
        let keys = item.keywords.join(" ").to_lowercase();
        let found = terms.iter().all(|t| label.contains(t) || keys.contains(t));
        // Chats were matched by whoever listed them, message text included.
        return (found || item.id.starts_with(CHAT_COMMAND_PREFIX)).then_some(KEYWORD);
    }
    let words = || label.split(|c: char| !c.is_alphanumeric());
    Some(if label == needle {
        EXACT
    } else if label.starts_with(needle) {
        PREFIX
    } else if words().any(|w| w == needle) {
        WORD
    } else if words().any(|w| w.starts_with(needle)) {
        WORD_PREFIX
    } else if label.contains(needle) {
        SUBSTRING
    } else {
        SCATTERED
    })
}

/// A heading and its graded rows.
type Group<'a> = (Option<&'a str>, Vec<(u8, &'a CommandItem)>);

/// The rows of `page` (`None` is the first list) for what was typed.
///
/// Rows stay in their groups. Groups follow their best row, rows their own grade, and ties keep
/// the listed order. Long lists wait for the first typed character.
pub fn rank_commands<'a>(
    commands: &'a [CommandItem],
    query: &str,
    page: Option<PalettePage>,
) -> Vec<&'a CommandItem> {
    let needle = query.trim().to_lowercase();
    let on_page = commands.iter().filter(|c| c.page == page);
    if needle.is_empty() {
        return on_page.filter(|c| !c.typed_only).collect();
    }
    let terms: Vec<&str> = needle.split_whitespace().collect();
    let mut groups: Vec<Group<'a>> = Vec::new();
    for item in on_page {
        let heading = item.category.as_deref();
        if groups.last().is_none_or(|(last, _)| *last != heading) {
            groups.push((heading, Vec::new()));
        }
        if let Some(grade) = score(item, &needle, &terms)
            && let Some((_, rows)) = groups.last_mut()
        {
            rows.push((grade, item));
        }
    }
    for (_, rows) in &mut groups {
        rows.sort_by_key(|(grade, _)| std::cmp::Reverse(*grade));
    }
    groups.sort_by_key(|(_, rows)| std::cmp::Reverse(rows.first().map_or(0, |(grade, _)| *grade)));
    let rows = groups.into_iter().flat_map(|(_, rows)| rows);
    rows.map(|(_, item)| item).collect()
}

/// Byte ranges of `text` that earned the row its place, merged and in order
/// (`components/ui/highlight-matches.tsx`).
pub fn match_ranges(text: &str, query: &str) -> Vec<std::ops::Range<usize>> {
    let lower = text.to_lowercase();
    if lower.len() != text.len() {
        return Vec::new();
    }
    let terms = query.to_lowercase();
    let mut found: Vec<_> = terms
        .split_whitespace()
        .flat_map(|t| lower.match_indices(t).map(|(at, m)| at..at + m.len()))
        .filter(|r| text.is_char_boundary(r.start) && text.is_char_boundary(r.end))
        .collect();
    found.sort_by_key(|r| (r.start, r.end));
    let mut merged: Vec<std::ops::Range<usize>> = Vec::new();
    for range in found {
        match merged.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => merged.push(range),
        }
    }
    merged
}

#[cfg(test)]
#[path = "command_rank_tests.rs"]
mod tests;
