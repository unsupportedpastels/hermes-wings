//! Sibling GFM column-alignment parser and bounded per-thread metadata store for tables.
//!
//! Stored beside `Block::Table` rather than as an extra enum field so unowned exhaustive
//! destructuring sites (`Block::Table { headers, rows }`) remain untouched and compatible.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::mem::size_of;
use std::ops::Range;
use std::sync::Arc;

use gpui::TextAlign;
use wings_ui::tracked_text::{sanitize_limit, sanitize_non_negative};

use super::inline_flow::{
    FIT_EPSILON_PX, FlowEllipsis, FlowEntry, InlineTextRun, PackedFlow, PackedFragment, PackedLine,
    add_finite, pack_inline_flow,
};
use crate::markdown::{Block, Inline, ListItem, split_table_cells};
use crate::view::display_text::is_break_ws;

const MAX_SETTLED_ENTRIES: usize = 1024;
const MAX_STREAMING_ENTRIES: usize = 128;
const MAX_SETTLED_BYTES: usize = 512 * 1024;
const MAX_STREAMING_BYTES: usize = 64 * 1024;
const MAX_CACHED_COLS: usize = 256;
const MAX_REPARSE_BYTES: usize = 256 * 1024;
const MAX_SIG_CELLS: usize = 16;
const MAX_SIG_BYTES: usize = 256;
const MAX_SIG_DEPTH: usize = 16;

/// Horizontal column alignment parsed from a GFM markdown table delimiter row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TableAlign {
    #[default]
    None,
    Left,
    Center,
    Right,
}

/// Parses one trimmed GFM table delimiter cell (`---`, `:---`, `:---:`, `---:`).
pub(crate) fn parse_align_cell(cell: &str) -> Option<TableAlign> {
    let left = cell.starts_with(':');
    let right = cell.ends_with(':');
    let core = cell.strip_prefix(':').unwrap_or(cell);
    let core = core.strip_suffix(':').unwrap_or(core);
    if core.is_empty() || !core.bytes().all(|b| b == b'-') {
        return None;
    }
    Some(match (left, right) {
        (true, true) => TableAlign::Center,
        (true, false) => TableAlign::Left,
        (false, true) => TableAlign::Right,
        (false, false) => TableAlign::None,
    })
}

/// Returns `true` when `line` is a valid GFM table delimiter row without allocating alignments.
pub(crate) fn is_table_delimiter(line: &str) -> bool {
    if !line.contains('|') {
        return false;
    }
    let cells = split_table_cells(line);
    !cells.is_empty() && cells.into_iter().all(|c| parse_align_cell(c).is_some())
}

/// Parses column alignments from a GFM table delimiter line, or `None` if invalid.
pub fn parse_table_alignments(line: &str) -> Option<Vec<TableAlign>> {
    if !line.contains('|') {
        return None;
    }
    let cells = split_table_cells(line);
    if cells.is_empty() {
        return None;
    }
    cells.into_iter().map(parse_align_cell).collect()
}

struct AlignEntry {
    rows_ptr: usize,
    headers_len: usize,
    rows_len: usize,
    sig: u64,
    alignments: Arc<[TableAlign]>,
}

struct AlignCache {
    entries: HashMap<usize, AlignEntry>,
    seqs: HashMap<usize, u64>,
    order: VecDeque<(usize, u64)>,
    next_seq: u64,
    total_bytes: usize,
    max_entries: usize,
    max_bytes: usize,
    evictions: u64,
}

impl AlignCache {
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

    fn entry_bytes(entry: &AlignEntry) -> usize {
        size_of::<AlignEntry>() + entry.alignments.len() * size_of::<TableAlign>()
    }

    fn remove(&mut self, ptr: usize) {
        if let Some(old) = self.entries.remove(&ptr) {
            self.total_bytes = self.total_bytes.saturating_sub(Self::entry_bytes(&old));
            self.seqs.remove(&ptr);
        }
    }

    fn insert(&mut self, ptr: usize, entry: AlignEntry) -> bool {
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

    fn get(&self, ptr: usize) -> Option<&AlignEntry> {
        self.entries.get(&ptr)
    }
}

struct AlignStore {
    settled: AlignCache,
    streaming: AlignCache,
    tracked_roots: HashSet<(usize, usize, usize)>,
    is_streaming: bool,
    parsed_any: bool,
    sink: Option<Vec<Vec<TableAlign>>>,
}

impl Default for AlignStore {
    fn default() -> Self {
        Self {
            settled: AlignCache::new(MAX_SETTLED_ENTRIES, MAX_SETTLED_BYTES),
            streaming: AlignCache::new(MAX_STREAMING_ENTRIES, MAX_STREAMING_BYTES),
            tracked_roots: HashSet::new(),
            is_streaming: false,
            parsed_any: false,
            sink: None,
        }
    }
}

thread_local! {
    static ALIGN_STORE: RefCell<AlignStore> = RefCell::new(AlignStore::default());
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
            // Numbered after the table is recorded, so its name does not count.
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

fn table_signature(headers: &[Vec<Inline>], rows: &[Vec<Vec<Inline>>]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    fnv_write(&mut hash, &headers.len().to_le_bytes());
    fnv_write(&mut hash, &rows.len().to_le_bytes());
    let (mut cells_left, mut budget) = (MAX_SIG_CELLS, MAX_SIG_BYTES);
    for cell in headers.iter().take(8) {
        if cells_left == 0 || budget == 0 {
            break;
        }
        hash_inlines_bounded(cell, &mut hash, &mut budget, 0);
        fnv_write(&mut hash, &[0xff]);
        cells_left -= 1;
    }
    for row in rows.iter().take(4) {
        for cell in row.iter().take(4) {
            if cells_left == 0 || budget == 0 {
                return hash;
            }
            hash_inlines_bounded(cell, &mut hash, &mut budget, 0);
            fnv_write(&mut hash, &[0xfe]);
            cells_left -= 1;
        }
    }
    hash
}

fn rows_addr(rows: &[Vec<Vec<Inline>>]) -> usize {
    if rows.is_empty() {
        0
    } else {
        rows.as_ptr().addr()
    }
}

fn make_entry(
    headers: &[Vec<Inline>],
    rows: &[Vec<Vec<Inline>>],
    alignments: Vec<TableAlign>,
) -> AlignEntry {
    AlignEntry {
        rows_ptr: rows_addr(rows),
        headers_len: headers.len(),
        rows_len: rows.len(),
        sig: table_signature(headers, rows),
        alignments: Arc::from(alignments),
    }
}

fn track_root(store: &mut AlignStore, key: (usize, usize, usize)) {
    if store.tracked_roots.len() >= MAX_SETTLED_ENTRIES {
        store.tracked_roots.clear();
    }
    store.tracked_roots.insert(key);
}

/// Records parsed GFM alignments beside a [`Block::Table`] without changing its enum layout.
pub(crate) fn record_alignments(
    headers: &[Vec<Inline>],
    rows: &[Vec<Vec<Inline>>],
    alignments: Vec<TableAlign>,
) {
    ALIGN_STORE.with(|cell| {
        let mut store = cell.borrow_mut();
        store.parsed_any = true;
        if let Some(sink) = store.sink.as_mut() {
            if !headers.is_empty() {
                sink.push(alignments);
            }
            return;
        }
        if headers.is_empty() {
            return;
        }
        let ptr = headers.as_ptr().addr();
        let has_explicit = alignments.iter().any(|&a| a != TableAlign::None);
        if !has_explicit || alignments.len() > MAX_CACHED_COLS {
            store.settled.remove(ptr);
            store.streaming.remove(ptr);
            return;
        }
        let entry = make_entry(headers, rows, alignments);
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

/// Looks up previously parsed GFM column alignments for a table's `(headers, rows)` buffers.
pub fn table_alignments_for(headers: &[Vec<Inline>], rows: &[Vec<Vec<Inline>>]) -> Vec<TableAlign> {
    if headers.is_empty() {
        return Vec::new();
    }
    let ptr = headers.as_ptr().addr();
    let rptr = rows_addr(rows);
    ALIGN_STORE
        .with(|cell| {
            let store = cell.borrow();
            let entry = store
                .streaming
                .get(ptr)
                .or_else(|| store.settled.get(ptr))?;
            let dims = entry.rows_ptr == rptr
                && entry.headers_len == headers.len()
                && entry.rows_len == rows.len();
            (dims && entry.sig == table_signature(headers, rows)).then(|| entry.alignments.to_vec())
        })
        .unwrap_or_default()
}

struct ParseScopeGuard {
    prev_streaming: bool,
    prev_parsed_any: bool,
    prev_sink: Option<Vec<Vec<TableAlign>>>,
}

impl Drop for ParseScopeGuard {
    fn drop(&mut self) {
        ALIGN_STORE.with(|cell| {
            let mut store = cell.borrow_mut();
            store.is_streaming = self.prev_streaming;
            store.parsed_any = self.prev_parsed_any || store.parsed_any;
            store.sink = self.prev_sink.take();
        });
    }
}

fn first_table_ptr(blocks: &[Block]) -> Option<usize> {
    for block in blocks {
        match block {
            Block::Table { headers, .. } if !headers.is_empty() => {
                return Some(headers.as_ptr().addr());
            }
            Block::Blockquote(inner) | Block::Callout { blocks: inner, .. } => {
                if let Some(p) = first_table_ptr(inner) {
                    return Some(p);
                }
            }
            Block::BulletList(items) | Block::OrderedList { items, .. } => {
                if let Some(p) = items.iter().find_map(|i| first_table_ptr(&i.children)) {
                    return Some(p);
                }
            }
            _ => {}
        }
    }
    None
}

fn rebind_list_items(
    items: &[ListItem],
    iter: &mut std::vec::IntoIter<Vec<TableAlign>>,
    store: &mut AlignStore,
) {
    for item in items {
        rebind_blocks(&item.children, iter, store);
    }
}

fn rebind_blocks(
    blocks: &[Block],
    iter: &mut std::vec::IntoIter<Vec<TableAlign>>,
    store: &mut AlignStore,
) {
    for block in blocks {
        match block {
            Block::Table { headers, rows } if !headers.is_empty() => {
                let Some(aligns) = iter.next() else {
                    return;
                };
                let ptr = headers.as_ptr().addr();
                if aligns.iter().any(|&a| a != TableAlign::None) && aligns.len() <= MAX_CACHED_COLS
                {
                    store.streaming.remove(ptr);
                    if store.settled.insert(ptr, make_entry(headers, rows, aligns)) {
                        store.tracked_roots.clear();
                    }
                } else {
                    store.settled.remove(ptr);
                }
            }
            Block::Blockquote(inner) | Block::Callout { blocks: inner, .. } => {
                rebind_blocks(inner, iter, store);
            }
            Block::BulletList(items) | Block::OrderedList { items, .. } => {
                rebind_list_items(items, iter, store);
            }
            _ => {}
        }
    }
}

/// Runs message-level markdown parsing while isolating streaming alignment state from settled rows.
pub(crate) fn parse_for_message(
    input: &str,
    streaming: bool,
    cached_parse: fn(&str, bool) -> Arc<[Block]>,
    reparse: fn(&str) -> Vec<Block>,
) -> Arc<[Block]> {
    let evictions_before = ALIGN_STORE.with(|c| c.borrow().settled.evictions);
    let (blocks, did_parse) = {
        let _guard = ALIGN_STORE.with(|c| {
            let mut s = c.borrow_mut();
            let g = ParseScopeGuard {
                prev_streaming: s.is_streaming,
                prev_parsed_any: s.parsed_any,
                prev_sink: s.sink.take(),
            };
            s.is_streaming = streaming;
            s.parsed_any = false;
            g
        });
        let blocks = cached_parse(input, streaming);
        let did = ALIGN_STORE.with(|c| c.borrow().parsed_any);
        (blocks, did)
    };
    if streaming || input.len() > MAX_REPARSE_BYTES || !input.contains('|') || !input.contains(':')
    {
        return blocks;
    }
    let Some(tptr) = first_table_ptr(&blocks) else {
        return blocks;
    };
    let root_key = (blocks.as_ptr().addr(), blocks.len(), tptr);
    let needs_rebind = ALIGN_STORE.with(|c| {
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
        let lists = {
            let _guard = ALIGN_STORE.with(|c| {
                let mut s = c.borrow_mut();
                let g = ParseScopeGuard {
                    prev_streaming: s.is_streaming,
                    prev_parsed_any: s.parsed_any,
                    prev_sink: s.sink.replace(Vec::new()),
                };
                s.parsed_any = false;
                g
            });
            let _ = reparse(input);
            ALIGN_STORE.with(|c| c.borrow_mut().sink.take().unwrap_or_default())
        };
        ALIGN_STORE.with(|c| {
            let mut s = c.borrow_mut();
            let mut iter = lists.into_iter();
            rebind_blocks(&blocks, &mut iter, &mut s);
            track_root(&mut s, root_key);
        });
    }
    blocks
}

/// Optional layout/rendering overrides for [`super::markdown_table::render_planned_inlines_with`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct InlineFlowOpts {
    pub(crate) text_align: TextAlign,
    pub(crate) single_line_ellipsis: bool,
}

/// Horizontal offset placing a packed line of `line_w` inside `avail_w` under `align`.
pub(crate) fn line_align_offset(align: TextAlign, avail_w: f32, line_w: f32) -> f32 {
    if !avail_w.is_finite() || !line_w.is_finite() || avail_w <= line_w {
        return 0.0;
    }
    match align {
        TextAlign::Left => 0.0,
        TextAlign::Center => (avail_w - line_w) * 0.5,
        TextAlign::Right => avail_w - line_w,
    }
}

fn fit_prefix_end(
    text: &str,
    range: Range<usize>,
    budget: f32,
    measure: &impl Fn(usize, usize, usize) -> f32,
    run_idx: usize,
) -> usize {
    if !budget.is_finite() {
        return if budget.is_sign_positive() {
            range.end
        } else {
            range.start
        };
    }
    if budget < -FIT_EPSILON_PX || range.start >= range.end {
        return range.start;
    }
    let ends: Vec<usize> = text[range.clone()]
        .char_indices()
        .map(|(i, ch)| range.start + i + ch.len_utf8())
        .collect();
    let (mut lo, mut hi) = (0usize, ends.len() + 1);
    while lo + 1 < hi {
        let mid = lo + (hi - lo) / 2;
        let w = measure(run_idx, range.start, ends[mid - 1]);
        if w.is_finite() && w.max(0.0) <= budget + FIT_EPSILON_PX {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    if lo == 0 { range.start } else { ends[lo - 1] }
}

fn truncated_flow(
    fragments: Vec<PackedFragment>,
    row_h: f32,
    lh: f32,
    width: f32,
    x: f32,
    code_idx: Option<usize>,
    tail_run: Option<(usize, usize)>,
) -> PackedFlow {
    let (w, h) = (
        sanitize_non_negative(width),
        sanitize_non_negative(row_h.max(lh)),
    );
    let line = PackedLine {
        y: 0.0,
        height: h,
        width: w,
        fragments,
    };
    let ellipsis = Some(FlowEllipsis {
        x,
        code_idx,
        tail_run,
    });
    PackedFlow {
        lines: vec![line],
        content_width: w,
        total_height: h,
        soft_wrapped: false,
        ellipsis,
    }
}

/// Packs `entries` onto one line ending in `…` when overflowing `max_width` or a hard newline.
pub(crate) fn pack_single_line_flow(
    runs: &[InlineTextRun],
    entries: &[FlowEntry],
    max_width: Option<f32>,
    base_line_height: f32,
    measure: &impl Fn(usize, usize, usize) -> f32,
    ellipsis_w: &impl Fn(Option<usize>) -> f32,
) -> PackedFlow {
    let limit = max_width.and_then(sanitize_limit);
    let lh = sanitize_non_negative(base_line_height);
    let mut packed = pack_inline_flow(runs, entries, None, lh, measure);
    let has_more = packed.lines.iter().skip(1).any(|l| !l.fragments.is_empty());
    if !has_more && limit.is_none_or(|lim| packed.content_width <= lim + FIT_EPSILON_PX) {
        packed.lines.truncate(1);
        if let Some(l) = packed.lines.first() {
            packed.total_height = l.height;
        }
        return packed;
    }
    let lim = limit.unwrap_or(f32::INFINITY);
    let body_ell = sanitize_non_negative(ellipsis_w(None));
    let (mut code_meta, mut widget_adv) = (Vec::new(), Vec::new());
    for &e in entries {
        if let FlowEntry::Code {
            code_idx: i,
            lead_x: l,
            trail_x: r,
            height: h,
            ..
        } = e
        {
            if code_meta.len() <= i {
                code_meta.resize(i + 1, (0.0, 0.0, lh));
            }
            code_meta[i] = (
                sanitize_non_negative(l),
                sanitize_non_negative(r),
                sanitize_non_negative(h),
            );
        } else if let FlowEntry::Widget {
            widget_idx: i,
            advance_w: a,
            ..
        } = e
        {
            if widget_adv.len() <= i {
                widget_adv.resize(i + 1, 0.0);
            }
            widget_adv[i] = sanitize_non_negative(a);
        }
    }
    let Some(line0) = packed.lines.into_iter().next() else {
        return truncated_flow(Vec::new(), lh, lh, body_ell, 0.0, None, None);
    };
    let (mut kept, mut row_h, mut cx, mut last_run) = (Vec::new(), lh, 0.0f32, None);
    for frag in line0.fragments {
        match frag {
            PackedFragment::Text { run_idx, range, x } => {
                let Some(r) = runs.get(run_idx) else {
                    continue;
                };
                if r.text.get(range.clone()).is_none() {
                    continue;
                }
                let fw = sanitize_non_negative(measure(run_idx, range.start, range.end));
                if add_finite(add_finite(x, fw), body_ell) <= lim + FIT_EPSILON_PX {
                    (cx, last_run) = (add_finite(x, fw), Some((run_idx, range.end)));
                    kept.push(PackedFragment::Text { run_idx, range, x });
                    continue;
                }
                let cut =
                    fit_prefix_end(&r.text, range.clone(), lim - x - body_ell, measure, run_idx);
                let vis =
                    range.start + r.text[range.start..cut].trim_end_matches(is_break_ws).len();
                let ex = if vis > range.start {
                    let pw = sanitize_non_negative(measure(run_idx, range.start, vis));
                    kept.push(PackedFragment::Text {
                        run_idx,
                        range: range.start..vis,
                        x,
                    });
                    add_finite(x, pw)
                } else {
                    x
                };
                return truncated_flow(
                    kept,
                    row_h,
                    lh,
                    add_finite(ex, body_ell),
                    ex,
                    None,
                    Some((run_idx, vis)),
                );
            }
            PackedFragment::Code {
                run_idx,
                code_idx,
                range,
                x,
                width,
                is_first,
                is_last,
            } => {
                let (lp, rp, ch) = code_meta.get(code_idx).copied().unwrap_or((0.0, 0.0, lh));
                let lpad = if is_first { lp } else { 0.0 };
                if is_last && add_finite(add_finite(x, width), body_ell) <= lim + FIT_EPSILON_PX {
                    (row_h, cx, last_run) = (
                        row_h.max(ch),
                        add_finite(x, width),
                        Some((run_idx, range.end)),
                    );
                    kept.push(PackedFragment::Code {
                        run_idx,
                        code_idx,
                        range,
                        x,
                        width,
                        is_first,
                        is_last,
                    });
                    continue;
                }
                let ce = sanitize_non_negative(ellipsis_w(Some(code_idx)));
                let budget = lim - x - lpad - ce - rp;
                let cut = runs
                    .get(run_idx)
                    .filter(|r| r.text.get(range.clone()).is_some())
                    .map_or(range.start, |r| {
                        fit_prefix_end(&r.text, range.clone(), budget, measure, run_idx)
                    });
                if cut > range.start {
                    let pw = sanitize_non_negative(measure(run_idx, range.start, cut));
                    let pill_w = add_finite(add_finite(lpad, pw), add_finite(ce, rp));
                    let ex = add_finite(add_finite(x, lpad), pw);
                    kept.push(PackedFragment::Code {
                        run_idx,
                        code_idx,
                        range: range.start..cut,
                        x,
                        width: pill_w,
                        is_first,
                        is_last: true,
                    });
                    return truncated_flow(
                        kept,
                        row_h.max(ch),
                        lh,
                        add_finite(x, pill_w),
                        ex,
                        Some(code_idx),
                        Some((run_idx, cut)),
                    );
                }
                return truncated_flow(
                    kept,
                    row_h,
                    lh,
                    add_finite(x, body_ell),
                    x,
                    None,
                    Some((run_idx, range.start)),
                );
            }
            PackedFragment::Widget {
                widget_idx,
                x,
                height,
            } => {
                let adv = widget_adv.get(widget_idx).copied().unwrap_or(0.0);
                if add_finite(add_finite(x, adv), body_ell) <= lim + FIT_EPSILON_PX {
                    (row_h, cx, last_run) = (row_h.max(height), add_finite(x, adv), None);
                    kept.push(PackedFragment::Widget {
                        widget_idx,
                        x,
                        height,
                    });
                } else {
                    return truncated_flow(
                        kept,
                        row_h,
                        lh,
                        add_finite(x, body_ell),
                        x,
                        None,
                        last_run,
                    );
                }
            }
        }
    }
    truncated_flow(
        kept,
        row_h,
        lh,
        add_finite(cx, body_ell),
        cx,
        None,
        last_run,
    )
}

#[cfg(test)]
pub(crate) fn evict_settled_for_test(headers: &[Vec<Inline>]) {
    if headers.is_empty() {
        return;
    }
    ALIGN_STORE.with(|c| {
        let mut s = c.borrow_mut();
        s.settled.remove(headers.as_ptr().addr());
        s.tracked_roots.clear();
    });
}
