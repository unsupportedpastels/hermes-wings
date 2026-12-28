//! Lazy incremental filter for raw Markdown byte spans that are never rendered as visible text
//! (non-empty inline link/image destinations `[label](url)` and headerless fenced-code info strings).
//!
//! Non-matching segments perform zero scanning. Matching segments carry forward line state (so
//! every byte is inspected at most once on the fast path while sparse multi-line matches still
//! skip untouched lines), never re-run the fast line check once `HiddenMdScanner` is active, and
//! lazily index backtick run lengths and unclosed-line parentheses so adversarial single-line
//! messages stay bounded instead of degrading to quadratic time.

use std::collections::HashMap;
use std::ops::Range;

use crate::model::{MessageRole, TranscriptMessage};

#[cfg(test)]
thread_local! {
    static WORK_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[inline]
fn count_work(n: usize) {
    #[cfg(test)]
    WORK_BYTES.with(|c| c.set(c.get().saturating_add(n)));
    #[cfg(not(test))]
    let _ = n;
}

/// Returns `true` when searchable segment `seg` (at segment offset `base`) is rendered through
/// the Markdown pipeline (assistant/non-user prose or reasoning summary, not user bubbles or tools).
#[inline]
pub(crate) fn is_markdown_segment(msg: &TranscriptMessage, base: usize, seg: &str) -> bool {
    msg.role != MessageRole::User
        && ((msg.error_card.is_none() && base == 0)
            || msg
                .reasoning_summary
                .as_deref()
                .is_some_and(|r| std::ptr::eq(r.as_ptr(), seg.as_ptr())))
}

/// Lazy incremental Markdown hidden-span filter for monotonically ordered matches in one segment.
pub(crate) enum HiddenMdFilter {
    Disabled,
    Pending(FastLine),
    Active(HiddenMdScanner),
}

impl HiddenMdFilter {
    #[inline]
    pub(crate) fn new(enabled: bool) -> Self {
        if enabled {
            Self::Pending(FastLine::default())
        } else {
            Self::Disabled
        }
    }

    #[inline]
    pub(crate) fn is_hidden(&mut self, seg: &str, s: usize, e: usize) -> bool {
        let b = seg.as_bytes();
        let line = match self {
            Self::Disabled => return false,
            Self::Pending(fast) => fast.check(b, s, e),
            Self::Active(sc) => return sc.is_hidden(b, s, e),
        };
        match line {
            LineCheck::Clean => false,
            LineCheck::Hidden => true,
            LineCheck::NeedScan => {
                *self = Self::Active(HiddenMdScanner::default());
                match self {
                    Self::Active(sc) => sc.is_hidden(b, s, e),
                    _ => unreachable!(),
                }
            }
        }
    }
}

enum LineCheck {
    Clean,
    Hidden,
    NeedScan,
}

/// Incremental line-local pre-check state (zero heap allocation).
///
/// For each match `(s, e)` with `end > scanned_end`, walks backward from `end` down to
/// `scanned_end` only: hitting `\n` resets to the new line (skipping untouched intermediate
/// lines), while reaching `scanned_end` merges with the cached line prefix so every byte is
/// scanned at most once across all matches on a huge single line.
#[derive(Default)]
pub(crate) struct FastLine {
    scanned_end: usize,
    line_start: usize,
    saw_special: bool,
    has_link: bool,
    has_close_bracket: bool,
    first_open_bracket: Option<usize>,
    has_fence: bool,
    cur_hidden: Option<Range<usize>>,
}

#[inline]
fn starts_with_fence(b: &[u8], line_start: usize, end: usize) -> bool {
    let mut j = line_start;
    while j < end && b[j] == b' ' && j - line_start < 3 {
        j += 1;
    }
    count_work((j + 3).min(end).saturating_sub(line_start));
    j + 3 <= end
        && ((b[j] == b'`' && b[j + 1] == b'`' && b[j + 2] == b'`')
            || (b[j] == b'~' && b[j + 1] == b'~' && b[j + 2] == b'~'))
}

impl FastLine {
    #[inline]
    fn check(&mut self, b: &[u8], s: usize, e: usize) -> LineCheck {
        if let Some(r) = self.cur_hidden.as_ref() {
            if s < r.end && e > r.start {
                return LineCheck::Hidden;
            }
            if r.end <= s {
                self.cur_hidden = None;
            }
        }
        let end = e.min(b.len());
        let prev_end = self.scanned_end;
        if end < prev_end {
            return LineCheck::NeedScan;
        }
        if end == prev_end {
            return if self.has_link || self.has_fence {
                LineCheck::NeedScan
            } else {
                LineCheck::Clean
            };
        }

        let mut i = end;
        let mut seg_special = false;
        let mut seg_link_close: Option<usize> = None;
        let mut seg_label_open = false;
        let mut seg_first_open: Option<usize> = None;
        let mut seg_any_close = false;
        let mut hit_nl: Option<usize> = None;

        while i > prev_end {
            i -= 1;
            let c = b[i];
            if IS_MD_SPECIAL[c as usize] == 0 {
                continue;
            }
            match c {
                b'\n' => {
                    hit_nl = Some(i + 1);
                    break;
                }
                b'`' | b'\\' | b'~' => seg_special = true,
                b'[' => {
                    seg_first_open = Some(i);
                    if seg_link_close.is_some_and(|close| i + 1 < close) {
                        seg_label_open = true;
                    }
                }
                b']' => {
                    seg_any_close = true;
                    if seg_link_close.is_some() {
                        seg_special = true;
                    } else if i + 1 < end && b[i + 1] == b'(' {
                        seg_link_close = Some(i);
                    }
                }
                _ => {}
            }
        }
        count_work(end - i);
        self.scanned_end = end;

        if let Some(nl_start) = hit_nl {
            // New line (line_start > 0): never eligible for the line-0 single-link shortcut.
            self.line_start = nl_start;
            self.saw_special = seg_special;
            self.has_link = seg_link_close.is_some();
            self.has_close_bracket = seg_any_close;
            self.first_open_bracket = seg_first_open;
            self.has_fence = seg_special && starts_with_fence(b, nl_start, end);
            if self.has_link || self.has_fence {
                return LineCheck::NeedScan;
            }
            return LineCheck::Clean;
        }

        // Same line as prev_end: check whether `](` straddled prev_end.
        let cross_link =
            prev_end > self.line_start && b[prev_end - 1] == b']' && b[prev_end] == b'(';
        let prev_special = self.saw_special;
        let prev_link = self.has_link;
        let prev_close = self.has_close_bracket;
        let prev_open = self.first_open_bracket;

        self.saw_special = prev_special || seg_special;
        self.has_link = prev_link || cross_link || seg_link_close.is_some();
        self.has_close_bracket = prev_close || seg_any_close;
        self.first_open_bracket = prev_open.or(seg_first_open);

        if cross_link {
            return LineCheck::NeedScan;
        }
        if let Some(close) = seg_link_close {
            let has_label = seg_label_open || prev_open.is_some_and(|ob| ob + 1 < close);
            if self.line_start == 0
                && !self.saw_special
                && !prev_link
                && !prev_close
                && has_label
                && let Some((r, _)) = scan_link_dest(b, close + 1)
                && s < r.end
                && e > r.start
            {
                self.cur_hidden = Some(r);
                return LineCheck::Hidden;
            }
            return LineCheck::NeedScan;
        }
        if prev_link {
            return LineCheck::NeedScan;
        }
        if self.saw_special && !self.has_fence && self.line_start + 5 >= prev_end {
            self.has_fence = starts_with_fence(b, self.line_start, end);
        }
        if self.has_fence {
            LineCheck::NeedScan
        } else {
            LineCheck::Clean
        }
    }
}

const IS_MD_SPECIAL: [u8; 256] = {
    let mut t = [0u8; 256];
    t[b'\n' as usize] = 1;
    t[b'\\' as usize] = 1;
    t[b'`' as usize] = 1;
    t[b'~' as usize] = 1;
    t[b'[' as usize] = 1;
    t[b']' as usize] = 1;
    t
};

/// Single-pass index of the last starting byte offset of each maximal backtick run length.
/// Populated lazily on the first opening backtick run inside [`HiddenMdScanner`].
struct TickIndex {
    small: [usize; 64],
    large: HashMap<usize, usize>,
}

impl TickIndex {
    fn build(b: &[u8], mut i: usize) -> Self {
        let start_all = i;
        let mut idx = Self {
            small: [usize::MAX; 64],
            large: HashMap::new(),
        };
        while i < b.len() {
            if b[i] == b'`' {
                let start = i;
                while i < b.len() && b[i] == b'`' {
                    i += 1;
                }
                let len = i - start;
                if len < idx.small.len() {
                    idx.small[len] = start;
                } else {
                    idx.large.insert(len, start);
                }
            } else {
                i += 1;
            }
        }
        count_work(b.len() - start_all);
        idx
    }

    #[inline]
    fn has_at_or_after(&self, count: usize, after: usize) -> bool {
        if count < self.small.len() {
            let pos = self.small[count];
            pos != usize::MAX && pos >= after
        } else {
            self.large.get(&count).is_some_and(|&pos| pos >= after)
        }
    }
}

/// Single-pass stack-matched parenthesis table for a line containing an unclosed `](`.
/// Populated lazily only after `scan_link_dest` fails on a line (zero cost for normal links).
struct ParenLine {
    start: usize,
    eol: usize,
    /// Sorted by opening `(` byte offset; holds `(open, close)` pairs.
    pairs: Vec<(usize, usize)>,
}

impl ParenLine {
    fn build(b: &[u8], start: usize) -> Self {
        let mut stack = Vec::new();
        let mut pairs = Vec::new();
        let mut j = start;
        while j < b.len() {
            match b[j] {
                b'\n' => break,
                b'\\' => j = (j + 1).min(b.len() - 1),
                b'(' => stack.push(j),
                b')' => {
                    if let Some(op) = stack.pop() {
                        pairs.push((op, j));
                    }
                }
                _ => {}
            }
            j += 1;
        }
        count_work(j - start);
        pairs.sort_unstable_by_key(|&(op, _)| op);
        Self {
            start,
            eol: j,
            pairs,
        }
    }

    #[inline]
    fn lookup(&self, open_paren: usize) -> Option<(Range<usize>, usize)> {
        let ix = self
            .pairs
            .binary_search_by_key(&open_paren, |&(op, _)| op)
            .ok()?;
        let close = self.pairs[ix].1;
        (close > open_paren + 1).then_some(((open_paren + 1)..close, close + 1))
    }
}

pub(crate) struct HiddenMdScanner {
    i: usize,
    line_start: bool,
    fence: Option<(u8, usize)>,
    code_ticks: usize,
    open_bracket: Option<usize>,
    cur_hidden: Option<Range<usize>>,
    tick_index: Option<Box<TickIndex>>,
    paren_line: Option<ParenLine>,
}

impl Default for HiddenMdScanner {
    fn default() -> Self {
        Self {
            i: 0,
            line_start: true,
            fence: None,
            code_ticks: 0,
            open_bracket: None,
            cur_hidden: None,
            tick_index: None,
            paren_line: None,
        }
    }
}

fn scan_link_dest(b: &[u8], open_paren: usize) -> Option<(Range<usize>, usize)> {
    let mut j = open_paren + 1;
    let mut depth = 1usize;
    while j < b.len() && depth > 0 {
        match b[j] {
            b'\n' => {
                count_work(j - open_paren);
                return None;
            }
            b'\\' => j = (j + 1).min(b.len() - 1),
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ => {}
        }
        j += 1;
    }
    count_work(j - open_paren);
    (depth == 0 && j > open_paren + 2).then_some(((open_paren + 1)..(j - 1), j))
}

impl HiddenMdScanner {
    fn is_hidden(&mut self, b: &[u8], s: usize, e: usize) -> bool {
        if self
            .cur_hidden
            .as_ref()
            .is_some_and(|r| s < r.end && e > r.start)
        {
            return true;
        }
        loop {
            if let Some(r) = self.cur_hidden.as_ref() {
                if s < r.end && e > r.start {
                    return true;
                }
                if r.end <= s {
                    self.cur_hidden = None;
                } else {
                    return false;
                }
            }
            if self.i >= e || self.i >= b.len() {
                return false;
            }
            self.advance_to_hidden_or(b, e);
        }
    }

    #[inline]
    fn has_closing_ticks(&mut self, b: &[u8], after: usize, count: usize) -> bool {
        let idx = self
            .tick_index
            .get_or_insert_with(|| Box::new(TickIndex::build(b, after)));
        idx.has_at_or_after(count, after)
    }

    fn scan_link_dest_indexed(
        &mut self,
        b: &[u8],
        open_paren: usize,
    ) -> Option<(Range<usize>, usize)> {
        if let Some(pl) = self.paren_line.as_ref() {
            if open_paren >= pl.start && open_paren < pl.eol {
                return pl.lookup(open_paren);
            }
            if open_paren >= pl.eol {
                self.paren_line = None;
            }
        }
        if let Some(found) = scan_link_dest(b, open_paren) {
            return Some(found);
        }
        // Only build the per-line stack table when a link actually failed to close on this line.
        let pl = ParenLine::build(b, open_paren);
        let out = pl.lookup(open_paren);
        self.paren_line = Some(pl);
        out
    }

    fn try_line_start(&mut self, b: &[u8]) -> Option<bool> {
        let mut j = self.i;
        while j < b.len() && b[j] == b' ' && j - self.i < 3 {
            j += 1;
        }
        if j == b.len() || b[j] == b'\n' || b[j] == b'\r' {
            count_work(j - self.i);
            self.open_bracket = None;
            return None;
        }
        if b[j] != b'`' && b[j] != b'~' {
            count_work(j - self.i + 1);
            return None;
        }
        let marker = b[j];
        let start = j;
        while j < b.len() && b[j] == marker {
            j += 1;
        }
        let count = j - start;
        if count < 3 {
            count_work(j - self.i);
            return None;
        }
        let eol = b[j..]
            .iter()
            .position(|&c| c == b'\n')
            .map_or(b.len(), |p| j + p);
        count_work(eol - self.i);
        let mut emitted = false;
        if let Some((fm, fc)) = self.fence {
            if fm == marker && count >= fc && b[j..eol].iter().all(u8::is_ascii_whitespace) {
                self.fence = None;
            }
        } else if marker == b'~' || !b[j..eol].contains(&b'`') {
            self.fence = Some((marker, count));
            self.open_bracket = None;
            if j < eol {
                self.cur_hidden = Some(j..eol);
                emitted = true;
            }
        }
        self.i = (eol + 1).min(b.len());
        self.line_start = true;
        Some(emitted)
    }

    fn advance_to_hidden_or(&mut self, b: &[u8], target: usize) {
        let limit = target.min(b.len());
        while self.i < limit {
            if self.line_start
                && self.code_ticks == 0
                && let Some(emitted) = self.try_line_start(b)
            {
                if emitted {
                    return;
                }
                continue;
            }
            let mut i = self.i;
            while i < limit && IS_MD_SPECIAL[b[i] as usize] == 0 {
                i += 1;
            }
            if i > self.i {
                count_work(i - self.i);
                self.line_start = false;
                self.i = i;
            }
            if self.i >= limit {
                break;
            }
            count_work(1);
            let ch = b[self.i];
            self.line_start = ch == b'\n';
            if self.fence.is_some() {
                self.i += 1;
                continue;
            }
            if ch == b'\\' && self.code_ticks == 0 {
                self.i = (self.i + 2).min(b.len());
                continue;
            }
            if ch == b'`' {
                let start = self.i;
                while self.i < b.len() && b[self.i] == b'`' {
                    self.i += 1;
                }
                let count = self.i - start;
                count_work(count.saturating_sub(1));
                if self.code_ticks == 0 {
                    if self.has_closing_ticks(b, self.i, count) {
                        self.code_ticks = count;
                    }
                } else if self.code_ticks == count {
                    self.code_ticks = 0;
                }
                continue;
            }
            if self.code_ticks == 0 {
                if ch == b'[' {
                    self.open_bracket = Some(self.i);
                } else if ch == b']'
                    && self.i + 1 < b.len()
                    && b[self.i + 1] == b'('
                    && self.open_bracket.take().is_some_and(|ob| ob + 1 < self.i)
                    && let Some((range, next)) = self.scan_link_dest_indexed(b, self.i + 1)
                {
                    self.cur_hidden = Some(range);
                    self.i = next;
                    return;
                }
            }
            self.i += 1;
        }
    }
}

#[cfg(test)]
#[path = "find_md_hidden_tests.rs"]
mod tests;
