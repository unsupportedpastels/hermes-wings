//! Bounded per-thread side-table preserving non-sequential written ordered-list markers.
//!
//! Stored beside `Block::OrderedList { start, items }` (and `ListItem`) so unowned callers
//! constructing or destructuring those types remain unchanged, matching `markdown_table_align.rs`.
//! Parity target: Hermes Desktop `6ecdb1f` `lib/remark-written-list-numbers.ts`.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::mem::size_of;
use std::sync::Arc;

use super::{Block, Inline, ListItem};

const MAX_SETTLED_ENTRIES: usize = 1024;
const MAX_STREAMING_ENTRIES: usize = 128;
const MAX_SETTLED_BYTES: usize = 512 * 1024;
const MAX_STREAMING_BYTES: usize = 64 * 1024;
const MAX_CACHED_ITEMS: usize = 4096;
const MAX_REPARSE_BYTES: usize = 256 * 1024;
const MAX_SIG_ITEMS: usize = 16;
const MAX_SIG_BYTES: usize = 256;
const MAX_SIG_DEPTH: usize = 8;

/// Returns `Some(written)` when an ordered list's authored item numbers should be displayed
/// verbatim, or `None` when standard sequential counting from `start` applies.
///
/// Mirrors `remark-written-list-numbers.ts:48-60`: repeated identical markers (`1. 1. 1.`)
/// and already-sequential runs (`1. 2. 3.`, `4. 5.`) return `None`.
pub(super) fn custom_written_numbers(start: usize, written: &[usize]) -> Option<Vec<usize>> {
    let first = *written.first()?;
    if written.len() <= 1 || written.iter().all(|&n| n == first) {
        return None;
    }
    if written
        .iter()
        .enumerate()
        .all(|(i, &n)| start.checked_add(i) == Some(n))
    {
        return None;
    }
    Some(written.to_vec())
}

struct NumEntry {
    start: usize,
    len: usize,
    sig: u64,
    numbers: Arc<[usize]>,
}

struct NumCache {
    entries: HashMap<usize, NumEntry>,
    seqs: HashMap<usize, u64>,
    order: VecDeque<(usize, u64)>,
    next_seq: u64,
    total_bytes: usize,
    max_entries: usize,
    max_bytes: usize,
    evictions: u64,
}

impl NumCache {
    fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            seqs: HashMap::new(),
            order: VecDeque::new(),
            next_seq: 0,
            total_bytes: 0,
            max_entries,
            max_bytes,
            evictions: 0,
        }
    }

    fn entry_bytes(entry: &NumEntry) -> usize {
        size_of::<NumEntry>() + entry.numbers.len() * size_of::<usize>()
    }

    fn remove(&mut self, ptr: usize) {
        if let Some(old) = self.entries.remove(&ptr) {
            self.total_bytes = self.total_bytes.saturating_sub(Self::entry_bytes(&old));
            self.seqs.remove(&ptr);
        }
    }

    fn insert(&mut self, ptr: usize, entry: NumEntry) -> bool {
        let bytes = Self::entry_bytes(&entry);
        if bytes > self.max_bytes {
            self.remove(ptr);
            return false;
        }
        self.remove(ptr);
        let before = self.evictions;
        while self.entries.len() >= self.max_entries
            || self.total_bytes.saturating_add(bytes) > self.max_bytes
        {
            let Some((old_ptr, old_seq)) = self.order.pop_front() else {
                break;
            };
            if self.seqs.get(&old_ptr).copied() == Some(old_seq) {
                self.remove(old_ptr);
                self.evictions = self.evictions.wrapping_add(1);
            }
        }
        if self.order.len() > self.max_entries.saturating_mul(4) {
            self.order
                .retain(|&(p, s)| self.seqs.get(&p).copied() == Some(s));
        }
        self.next_seq = self.next_seq.wrapping_add(1);
        self.seqs.insert(ptr, self.next_seq);
        self.order.push_back((ptr, self.next_seq));
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.entries.insert(ptr, entry);
        self.evictions != before
    }

    fn get(&self, ptr: usize) -> Option<&NumEntry> {
        self.entries.get(&ptr)
    }
}

struct ReparsedList {
    start: usize,
    len: usize,
    sig: u64,
    numbers: Option<Arc<[usize]>>,
}

type ReparseSink = HashMap<usize, ReparsedList>;

struct NumStore {
    settled: NumCache,
    streaming: NumCache,
    tracked_roots: HashSet<(usize, usize, usize)>,
    is_streaming: bool,
    parsed_any: bool,
    last_cached_parsed: bool,
    suppress: bool,
    sink: Option<ReparseSink>,
}

impl Default for NumStore {
    fn default() -> Self {
        Self {
            settled: NumCache::new(MAX_SETTLED_ENTRIES, MAX_SETTLED_BYTES),
            streaming: NumCache::new(MAX_STREAMING_ENTRIES, MAX_STREAMING_BYTES),
            tracked_roots: HashSet::new(),
            is_streaming: false,
            parsed_any: false,
            last_cached_parsed: false,
            suppress: false,
            sink: None,
        }
    }
}

thread_local! {
    static NUM_STORE: RefCell<NumStore> = RefCell::new(NumStore::default());
}

fn fnv_write(hash: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *hash ^= u64::from(b);
        *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
}

fn hash_inlines_bounded(inlines: &[Inline], hash: &mut u64, budget: &mut usize, depth: usize) {
    if *budget == 0 || depth >= MAX_SIG_DEPTH {
        return;
    }
    for inline in inlines {
        if *budget == 0 {
            return;
        }
        let (tag, text): (u8, &str) = match inline {
            Inline::Text(s) => (1, s),
            Inline::Code(s) => (2, s),
            Inline::Math(s) => (3, s),
            // Numbered after the list is recorded, so its name does not count.
            Inline::FootnoteRef(_) => (4, ""),
            Inline::Link { label, .. } => (5, label),
            Inline::Image { alt, .. } => (6, alt),
            Inline::GitHubPr { url, .. } => (7, url),
            Inline::LinearIssue { identifier, .. } => (8, identifier),
            Inline::Mention { text, .. } => (12, text),
            Inline::Bold(xs) => {
                fnv_write(hash, &[9]);
                hash_inlines_bounded(xs, hash, budget, depth + 1);
                continue;
            }
            Inline::Italic(xs) => {
                fnv_write(hash, &[10]);
                hash_inlines_bounded(xs, hash, budget, depth + 1);
                continue;
            }
            Inline::Strikethrough(xs) => {
                fnv_write(hash, &[11]);
                hash_inlines_bounded(xs, hash, budget, depth + 1);
                continue;
            }
        };
        fnv_write(hash, &[tag]);
        let take = text.len().min(*budget);
        fnv_write(hash, &text.as_bytes()[..take]);
        *budget -= take;
    }
}

fn list_signature(start: usize, items: &[ListItem]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    fnv_write(&mut hash, &start.to_le_bytes());
    fnv_write(&mut hash, &items.len().to_le_bytes());
    let mut budget = MAX_SIG_BYTES;
    for item in items.iter().take(MAX_SIG_ITEMS) {
        if budget == 0 {
            break;
        }
        hash_inlines_bounded(item.lead().0, &mut hash, &mut budget, 0);
        fnv_write(&mut hash, &item.children.len().to_le_bytes());
        fnv_write(&mut hash, &[0xff]);
    }
    hash
}

fn track_root(store: &mut NumStore, key: (usize, usize, usize)) {
    if store.tracked_roots.len() >= MAX_SETTLED_ENTRIES {
        store.tracked_roots.clear();
    }
    store.tracked_roots.insert(key);
}

/// Records non-sequential written numbers beside a freshly collected ordered-list buffer.
pub(super) fn record_written_numbers(start: usize, items: &[ListItem], written: &[usize]) {
    if items.is_empty() {
        return;
    }
    let custom = custom_written_numbers(start, written)
        .filter(|w| w.len() == items.len() && w.len() <= MAX_CACHED_ITEMS);
    NUM_STORE.with(|cell| {
        let mut store = cell.borrow_mut();
        if store.suppress {
            return;
        }
        store.parsed_any = true;
        if let Some(sink) = store.sink.as_mut() {
            sink.insert(
                items.as_ptr().addr(),
                ReparsedList {
                    start,
                    len: items.len(),
                    sig: list_signature(start, items),
                    numbers: custom.map(Arc::from),
                },
            );
            return;
        }
        let ptr = items.as_ptr().addr();
        let Some(nums) = custom else {
            store.settled.remove(ptr);
            store.streaming.remove(ptr);
            return;
        };
        let entry = NumEntry {
            start,
            len: items.len(),
            sig: list_signature(start, items),
            numbers: Arc::from(nums),
        };
        if store.is_streaming {
            store.settled.remove(ptr);
            store.streaming.insert(ptr, entry);
        } else {
            store.streaming.remove(ptr);
            if store.settled.insert(ptr, entry) {
                store.tracked_roots.clear();
            }
        }
    });
}

/// Looks up recorded non-sequential written numbers for `items`, returning `None` for normal lists.
pub(super) fn written_numbers_for(start: usize, items: &[ListItem]) -> Option<Arc<[usize]>> {
    if items.is_empty() {
        return None;
    }
    let ptr = items.as_ptr().addr();
    NUM_STORE.with(|cell| {
        let store = cell.borrow();
        let entry = store
            .streaming
            .get(ptr)
            .or_else(|| store.settled.get(ptr))?;
        let ok = entry.start == start
            && entry.len == items.len()
            && entry.sig == list_signature(start, items);
        ok.then(|| Arc::clone(&entry.numbers))
    })
}

/// Returns the displayed marker number for each item in an ordered list, preserving written
/// non-sequential numbers (such as `1, 3, 6` or `3, 2, 1`) while counting up from `start` for
/// sequential and repeated-marker lists (`1, 1, 1`).
pub fn ordered_list_numbers(start: usize, items: &[ListItem]) -> Vec<usize> {
    if let Some(written) = written_numbers_for(start, items) {
        return written.to_vec();
    }
    (0..items.len()).map(|i| start.saturating_add(i)).collect()
}

struct ScopeGuard {
    prev_streaming: bool,
    prev_parsed_any: bool,
    prev_suppress: bool,
    prev_sink: Option<ReparseSink>,
}

impl ScopeGuard {
    fn enter(streaming: bool, suppress: bool, sink: Option<ReparseSink>) -> Self {
        NUM_STORE.with(|cell| {
            let mut s = cell.borrow_mut();
            let guard = Self {
                prev_streaming: s.is_streaming,
                prev_parsed_any: s.parsed_any,
                prev_suppress: s.suppress,
                prev_sink: s.sink.take(),
            };
            s.is_streaming = streaming;
            s.parsed_any = false;
            s.suppress = suppress;
            s.sink = sink;
            guard
        })
    }
}

impl Drop for ScopeGuard {
    fn drop(&mut self) {
        NUM_STORE.with(|cell| {
            let mut s = cell.borrow_mut();
            s.is_streaming = self.prev_streaming;
            s.parsed_any = self.prev_parsed_any || s.parsed_any;
            s.suppress = self.prev_suppress;
            s.sink = self.prev_sink.take();
        });
    }
}

fn first_ordered_list_ptr(blocks: &[Block]) -> Option<usize> {
    for block in blocks {
        match block {
            Block::OrderedList { items, .. } if !items.is_empty() => {
                return Some(items.as_ptr().addr());
            }
            Block::Blockquote(inner) | Block::Callout { blocks: inner, .. } => {
                if let Some(p) = first_ordered_list_ptr(inner) {
                    return Some(p);
                }
            }
            Block::BulletList(items) => {
                if let Some(p) = items
                    .iter()
                    .find_map(|i| first_ordered_list_ptr(&i.children))
                {
                    return Some(p);
                }
            }
            _ => {}
        }
    }
    None
}

fn rebind_blocks_paired(
    cached: &[Block],
    fresh: &[Block],
    sink: &mut ReparseSink,
    store: &mut NumStore,
) {
    for (cb, fb) in cached.iter().zip(fresh.iter()) {
        match (cb, fb) {
            (
                Block::OrderedList {
                    start: cs,
                    items: ci,
                },
                Block::OrderedList {
                    start: fs,
                    items: fi,
                },
            ) if cs == fs && ci.len() == fi.len() => {
                for (c_item, f_item) in ci.iter().zip(fi.iter()) {
                    rebind_blocks_paired(&c_item.children, &f_item.children, sink, store);
                }
                if ci.is_empty() {
                    continue;
                }
                let cptr = ci.as_ptr().addr();
                let Some(recorded) = sink.remove(&fi.as_ptr().addr()) else {
                    store.settled.remove(cptr);
                    continue;
                };
                let csig = list_signature(*cs, ci);
                if recorded.start != *cs || recorded.len != ci.len() || recorded.sig != csig {
                    continue;
                }
                if let Some(numbers) = recorded.numbers {
                    let entry = NumEntry {
                        start: *cs,
                        len: ci.len(),
                        sig: csig,
                        numbers,
                    };
                    store.streaming.remove(cptr);
                    if store.settled.insert(cptr, entry) {
                        store.tracked_roots.clear();
                    }
                } else {
                    store.settled.remove(cptr);
                }
            }
            (Block::Blockquote(ci), Block::Blockquote(fi))
            | (Block::Callout { blocks: ci, .. }, Block::Callout { blocks: fi, .. }) => {
                rebind_blocks_paired(ci, fi, sink, store);
            }
            (Block::BulletList(ci), Block::BulletList(fi)) => {
                for (c_item, f_item) in ci.iter().zip(fi.iter()) {
                    rebind_blocks_paired(&c_item.children, &f_item.children, sink, store);
                }
            }
            _ => {}
        }
    }
}

fn cached_parse_scoped(input: &str, streaming: bool) -> Arc<[Block]> {
    let _guard = ScopeGuard::enter(streaming, false, None);
    let blocks = crate::markdown::parse_cache::parse_markdown_for_message(input, streaming);
    let did = NUM_STORE.with(|c| c.borrow().parsed_any);
    NUM_STORE.with(|c| c.borrow_mut().last_cached_parsed = did);
    blocks
}

fn reparse_suppressed(input: &str) -> Vec<Block> {
    let _guard = ScopeGuard::enter(false, true, None);
    crate::markdown::parse_reply(input)
}

/// Parses a message's markdown while keeping both table-alignment and written-list-number
/// side-tables isolated between streaming and settled entries, rebinding after eviction.
pub(crate) fn parse_for_message(input: &str, streaming: bool) -> Arc<[Block]> {
    let evictions_before = NUM_STORE.with(|c| c.borrow().settled.evictions);
    NUM_STORE.with(|c| c.borrow_mut().last_cached_parsed = false);
    let blocks = crate::markdown_render::markdown_table::parse_for_message(
        input,
        streaming,
        cached_parse_scoped,
        reparse_suppressed,
    );
    let did_parse = NUM_STORE.with(|c| c.borrow().last_cached_parsed);
    if streaming || input.len() > MAX_REPARSE_BYTES {
        return blocks;
    }
    let Some(lptr) = first_ordered_list_ptr(&blocks) else {
        return blocks;
    };
    let root_key = (blocks.as_ptr().addr(), blocks.len(), lptr);
    let needs_rebind = NUM_STORE.with(|c| {
        let mut s = c.borrow_mut();
        if s.tracked_roots.contains(&root_key) {
            return false;
        }
        if did_parse && s.settled.evictions == evictions_before {
            track_root(&mut s, root_key);
            return false;
        }
        true
    });
    if needs_rebind {
        let (fresh, mut sink) = {
            let _guard = ScopeGuard::enter(false, false, Some(HashMap::new()));
            let fresh = crate::markdown::parse_reply(input);
            let sink = NUM_STORE.with(|c| c.borrow_mut().sink.take().unwrap_or_default());
            (fresh, sink)
        };
        NUM_STORE.with(|c| {
            let mut s = c.borrow_mut();
            if blocks.len() == fresh.len() {
                rebind_blocks_paired(&blocks, &fresh, &mut sink, &mut s);
            }
            track_root(&mut s, root_key);
        });
        drop(fresh);
    }
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::{parse_markdown, parse_markdown_for_message};

    fn top_numbers(md: &str) -> Vec<usize> {
        let blocks = parse_markdown(md);
        let Block::OrderedList { start, items } = blocks
            .iter()
            .find(|b| matches!(b, Block::OrderedList { .. }))
            .expect("ordered list")
        else {
            unreachable!();
        };
        ordered_list_numbers(*start, items)
    }

    #[test]
    fn desktop_written_list_number_cases_and_nested_lists() {
        let cases = [
            ("1. one\n3. three\n6. six", vec![1, 3, 6]),
            ("3. bronze\n2. silver\n1. gold", vec![3, 2, 1]),
            ("1. a\n2. b\n3. c", vec![1, 2, 3]),
            ("4. d\n5. e", vec![4, 5]),
            ("1. a\n1. b\n1. c", vec![1, 2, 3]),
            ("7. a\n7. b", vec![7, 8]),
            ("1. a\n1. b\n4. c", vec![1, 1, 4]),
            ("0. zero\n2. two\n9. nine", vec![0, 2, 9]),
            ("2) second\n5) fifth", vec![2, 5]),
            ("5. only", vec![5]),
        ];
        for (md, expected) in cases {
            assert_eq!(top_numbers(md), expected, "md={md:?}");
        }

        // Sequential and repeated lists do not store custom entries.
        assert_eq!(custom_written_numbers(1, &[1, 2, 3]), None);
        assert_eq!(custom_written_numbers(4, &[4, 5]), None);
        assert_eq!(custom_written_numbers(1, &[1, 1, 1]), None);
        assert_eq!(custom_written_numbers(1, &[1]), None);
        assert_eq!(
            custom_written_numbers(usize::MAX, &[usize::MAX, 1]),
            Some(vec![usize::MAX, 1])
        );

        // Nested ordered lists preserve their own written numbers independently.
        let nested = "1. outer-one\n   10. inner-ten\n   4. inner-four\n5. outer-five\n";
        let blocks = parse_markdown(nested);
        let [Block::OrderedList { start, items }] = blocks.as_slice() else {
            panic!("expected outer ordered list");
        };
        assert_eq!(ordered_list_numbers(*start, items), vec![1, 5]);
        let [
            Block::OrderedList {
                start: cs,
                items: ci,
            },
        ] = items[0].children.as_slice()
        else {
            panic!("expected inner ordered list");
        };
        assert_eq!(ordered_list_numbers(*cs, ci), vec![10, 4]);
    }

    #[test]
    fn rebinds_written_numbers_after_settled_eviction_and_isolates_streaming() {
        crate::markdown::parse_cache::clear_caches();
        let src = "Steps:\n\n1. first\n4. fourth\n9. ninth\n";
        let first = parse_markdown_for_message(src, false);
        let Block::OrderedList { start, items } = &first[1] else {
            panic!("expected ordered list");
        };
        assert_eq!(ordered_list_numbers(*start, items), vec![1, 4, 9]);

        // Simulate streaming parses without evicting settled state.
        for n in 0..16 {
            let s = format!("2. s{n}\n8. t{n}\n");
            let parsed = parse_markdown_for_message(&s, true);
            let [
                Block::OrderedList {
                    start: ss,
                    items: si,
                },
            ] = parsed.as_ref()
            else {
                panic!("expected streaming ordered list");
            };
            assert_eq!(ordered_list_numbers(*ss, si), vec![2, 8]);
        }
        assert_eq!(ordered_list_numbers(*start, items), vec![1, 4, 9]);

        // Evict settled side-table entry while parse_cache still holds `first`.
        NUM_STORE.with(|c| {
            let mut s = c.borrow_mut();
            s.settled.remove(items.as_ptr().addr());
            s.tracked_roots.clear();
        });
        assert_eq!(ordered_list_numbers(*start, items), vec![1, 2, 3]);

        // Next `parse_markdown_for_message` cache hit must rebind written numbers.
        let second = parse_markdown_for_message(src, false);
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(ordered_list_numbers(*start, items), vec![1, 4, 9]);
        crate::markdown::parse_cache::clear_caches();
    }

    #[test]
    fn rebind_after_eviction_does_not_transfer_numbers_to_preceding_html_ol() {
        crate::markdown::parse_cache::clear_caches();
        let src = "<ol><li>a</li><li>b</li></ol>\n\n1. a\n4. b\n";
        let first = parse_markdown_for_message(src, false);
        let Block::OrderedList {
            start: hs,
            items: hi,
        } = &first[0]
        else {
            panic!("expected HTML ordered list first");
        };
        let Block::OrderedList {
            start: ms,
            items: mi,
        } = &first[1]
        else {
            panic!("expected markdown ordered list second");
        };
        assert_eq!(ordered_list_numbers(*hs, hi), vec![1, 2]);
        assert_eq!(ordered_list_numbers(*ms, mi), vec![1, 4]);

        NUM_STORE.with(|c| {
            let mut s = c.borrow_mut();
            s.settled.remove(mi.as_ptr().addr());
            s.tracked_roots.clear();
        });
        assert_eq!(ordered_list_numbers(*ms, mi), vec![1, 2]);

        let second = parse_markdown_for_message(src, false);
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(ordered_list_numbers(*hs, hi), vec![1, 2]);
        assert_eq!(ordered_list_numbers(*ms, mi), vec![1, 4]);
        crate::markdown::parse_cache::clear_caches();
    }
}
