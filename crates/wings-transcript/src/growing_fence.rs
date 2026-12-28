//! The open code of a simple reply is also its exact prefix key: keep the original
//! header and account for the one final LF omitted by `lines().join("\n")`.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::Arc;

use crate::markdown::{Block, Inline, parse_cache::MAX_MARKDOWN_ENTRY_BYTES};

/// One latest snapshot per growing reply, up to 2 MiB of payload per thread.
pub(super) const MAX_FENCES: usize = 4;
const MAX_RETAINED: usize = 512 * 1024;

struct Fence {
    header: Box<str>,
    marker: [u8; 3],
    len: usize,
    blocks: Arc<[Block]>,
}

thread_local! {
    static OPEN: RefCell<VecDeque<Fence>> = const { RefCell::new(VecDeque::new()) };
}

fn body(raw: &str) -> &str {
    raw.strip_suffix('\n').unwrap_or(raw)
}

impl Fence {
    fn matches(&self, input: &str) -> bool {
        let Some(Block::CodeBlock { code, .. }) = self.blocks.last() else {
            return false;
        };
        input
            .get(..self.len)
            .and_then(|old| old.strip_prefix(&*self.header))
            .is_some_and(|tail| body(tail) == code)
    }

    fn keep(self) {
        let Some((Block::CodeBlock { lang, code }, intro)) = self.blocks.split_last() else {
            return;
        };
        // No list/table side tables or nested blocks to retain or rebind.
        let prose = match intro {
            [] => 0,
            [Block::Paragraph(inlines)] => {
                let [Inline::Text(text)] = inlines.as_slice() else {
                    return;
                };
                inlines.capacity() * size_of::<Inline>() + text.capacity()
            }
            _ => return,
        };
        let bytes = size_of_val(&*self.blocks)
            + self.header.len()
            + prose
            + lang.as_ref().map_or(0, String::capacity)
            + code.capacity();
        if bytes <= MAX_RETAINED {
            OPEN.with_borrow_mut(|open| {
                open.truncate(MAX_FENCES - 1);
                open.push_front(self);
            });
        }
    }
}

/// Seed only from a real top-level parse, before any cutting. A closed fence,
/// even at EOF, cannot account for every byte after the opening line as code.
pub(super) fn remember(input: &str, starts: &[usize], blocks: &Arc<[Block]>) {
    if input.len() > MAX_MARKDOWN_ENTRY_BYTES || blocks.len() > 2 {
        return;
    }
    let Some(Block::CodeBlock { lang, code }) = blocks.last() else {
        return;
    };
    let Some(&at) = starts.last() else { return };
    if at > super::PIECE || crate::mermaid::classify_fence(lang.as_deref()).is_some() {
        return;
    }
    let Some((line, raw)) = input[at..].split_once('\n') else {
        return;
    };
    let marker = if line.starts_with("```") {
        *b"```"
    } else if line.starts_with("~~~") {
        *b"~~~"
    } else {
        return;
    };
    let header = &input[..input.len() - raw.len()];
    if header.len() <= super::PIECE
        && body(raw) == code
        && !input.contains(['\r', '<'])
        && !input.contains("[^")
    {
        Fence {
            header: header.into(),
            marker,
            len: input.len(),
            blocks: blocks.clone(),
        }
        .keep();
    }
}

pub(super) fn grow(input: &str) -> Option<Arc<[Block]>> {
    if input.len() > MAX_MARKDOWN_ENTRY_BYTES {
        return None;
    }
    let mut fence = OPEN.with_borrow_mut(|open| {
        // A newer reply may be a shorter prefix of the one being repainted.
        let index = open
            .iter()
            .position(|f| f.len == input.len() && f.matches(input))
            .or_else(|| {
                open.iter()
                    .position(|f| f.len < input.len() && f.matches(input))
            })?;
        open.remove(index)
    })?;
    if input.len() > fence.len {
        append(&mut fence, input)?;
    }
    let blocks = fence.blocks.clone();
    fence.keep();
    Some(blocks)
}

fn append(fence: &mut Fence, input: &str) -> Option<()> {
    // Include two bytes of overlap for a split closing run or footnote. A longer
    // opener also needs at least three markers to close. Work on bytes, not a
    // potentially mid-character string slice. CR and HTML need a document parse.
    let added = &input.as_bytes()[fence.len - 2..];
    if added
        .windows(3)
        .any(|w| w == fence.marker || &w[1..] == b"[^" || matches!(w[2], b'\r' | b'<'))
    {
        return None;
    }
    // A previous paint may still own the old blocks. Otherwise this extends the
    // original allocation, including the previous last LF when it becomes internal.
    let Block::CodeBlock { code, .. } = Arc::make_mut(&mut fence.blocks).last_mut()? else {
        return None;
    };
    let raw = &input[fence.header.len()..];
    code.push_str(&body(raw)[code.len()..]);
    fence.len = input.len();
    Some(())
}

#[test]
fn spare_code_capacity_counts_against_the_budget() {
    let mut code = String::with_capacity(MAX_RETAINED);
    code.push_str(&"x".repeat(super::PIECE));
    let input = format!("```\n{code}");
    let blocks = Arc::from([Block::CodeBlock { lang: None, code }]);
    remember(&input, &[0], &blocks);
    assert!(grow(&(input + "more")).is_none());
}
