//! Near-viewport visibility tracking and streaming-tail completion checks for
//! GitHub PR and Linear issue link chips.
//!
//! Matches Hermes Desktop `e4ff9836cc7c` (`github-pr-link.tsx:52`,
//! `linear-issue-link.tsx:59`, `NEAR_VIEWPORT_MARGIN = '200px'`).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gpui::{App, Bounds, Canvas, Div, Pixels, ScrollHandle, Styled, Window, canvas};
use wings_ui::Theme;
use wings_ui::scale::design;

use crate::hover::ChipBoundsMap;
use crate::markdown::Block;
use crate::model::{ActionHandler, TranscriptAction, TranscriptState};

/// Distance outside the visible scroll viewport within which a link chip counts as near (`200px`).
pub const NEAR_VIEWPORT_MARGIN_PX: f32 = 200.0;
const MAX_RECORDED_CHIPS: usize = 512;
const MAX_TAIL_SCAN_BYTES: usize = 512;

/// Identifies whether a tracked link points to a GitHub pull request or a Linear issue.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LinkKind {
    GitHubPr,
    LinearIssue,
}

/// Canonical deduplication key for a tracked link (`owner/repo#n` or `workspace/ID`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LinkKey {
    pub kind: LinkKind,
    pub canonical: String,
}

/// One complete, deduplicated link chip currently within the near-viewport band.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VisibleLink {
    pub kind: LinkKind,
    pub canonical: String,
    pub url: String,
    pub row_index: Option<usize>,
}

impl VisibleLink {
    /// Returns the canonical deduplication key for this link.
    pub fn key(&self) -> LinkKey {
        LinkKey {
            kind: self.kind,
            canonical: self.canonical.clone(),
        }
    }
}

#[derive(Clone, Debug)]
struct RecordedChip {
    order: u64,
    kind: LinkKind,
    canonical: String,
    url: String,
    bounds: [f32; 4],
    mask: [f32; 4],
    scroll_y: f32,
    row_index: Option<usize>,
}

#[derive(Clone, Debug, Default)]
struct VisibilityInner {
    render_frame: u64,
    samples_frame: u64,
    rendered_this_frame: usize,
    next_order: u64,
    generation: u64,
    scroll: Option<ScrollHandle>,
    samples: Vec<RecordedChip>,
    rendered_keys: HashSet<LinkKey>,
    rendered_rows: HashMap<LinkKey, Vec<usize>>,
}

impl VisibilityInner {
    fn bump(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }

    fn clear_samples(&mut self) -> bool {
        let had = !self.samples.is_empty()
            || !self.rendered_keys.is_empty()
            || !self.rendered_rows.is_empty();
        self.samples.clear();
        self.rendered_keys.clear();
        self.rendered_rows.clear();
        had
    }
}

/// Cheaply cloneable tracker recording prepainted link chips for one transcript or room surface.
#[derive(Clone, Debug, Default)]
pub struct LinkVisibility(Rc<RefCell<VisibilityInner>>);

impl LinkVisibility {
    /// Attaches the enclosing vertical [`ScrollHandle`] so cached-pane scroll deltas shift bounds.
    pub fn set_scroll(&self, scroll: ScrollHandle) {
        self.0.borrow_mut().scroll = Some(scroll);
    }

    /// Monotonic counter incremented when recorded chip samples change or clear.
    pub fn generation(&self) -> u64 {
        self.0.borrow().generation
    }

    /// Clears all recorded chip samples and bumps [`Self::generation`] if any existed.
    pub fn clear(&self) {
        let mut inner = self.0.borrow_mut();
        inner.render_frame = inner.render_frame.wrapping_add(1);
        inner.samples_frame = inner.render_frame;
        inner.rendered_this_frame = 0;
        inner.next_order = 0;
        if inner.clear_samples() {
            inner.bump();
        }
    }

    /// Starts a new render frame (for hosts rendering blocks outside `render_transcript`).
    pub fn begin_frame(&self) {
        let mut inner = self.0.borrow_mut();
        inner.render_frame = inner.render_frame.wrapping_add(1);
        inner.rendered_this_frame = 0;
        inner.next_order = 0;
    }

    /// Finishes a render frame, clearing prior samples when no link chips rendered.
    pub fn finish_frame(&self) {
        let mut inner = self.0.borrow_mut();
        if inner.rendered_this_frame == 0 {
            inner.samples_frame = inner.render_frame;
            if inner.clear_samples() {
                inner.bump();
            }
        }
    }

    fn register_render(&self) -> (u64, u64) {
        let mut inner = self.0.borrow_mut();
        let order = inner.next_order;
        inner.next_order = order.wrapping_add(1);
        inner.rendered_this_frame = inner.rendered_this_frame.saturating_add(1);
        (inner.render_frame, order)
    }

    fn record_sample(
        &self,
        meta: (u64, u64, LinkKind, Option<usize>),
        canonical: &str,
        url: &str,
        bounds: Bounds<Pixels>,
        mask: Bounds<Pixels>,
    ) {
        let (frame, order, kind, row_index) = meta;
        let Some(b) = rect_f32(bounds) else { return };
        let Some(m) = rect_f32(mask) else { return };
        let mut inner = self.0.borrow_mut();
        if frame < inner.samples_frame {
            return;
        }
        let mut changed = false;
        if frame > inner.samples_frame {
            inner.clear_samples();
            inner.samples_frame = frame;
            changed = true;
        }
        let scroll_y = inner
            .scroll
            .as_ref()
            .map_or(0.0, |s| finite_or_zero(design(s.offset().y)));
        if let Some(existing) = inner.samples.iter_mut().find(|s| s.order == order) {
            if existing.bounds != b
                || existing.mask != m
                || existing.scroll_y.to_bits() != scroll_y.to_bits()
            {
                existing.bounds = b;
                existing.mask = m;
                existing.scroll_y = scroll_y;
                changed = true;
            }
        } else if inner.samples.len() < MAX_RECORDED_CHIPS {
            let key = LinkKey {
                kind,
                canonical: canonical.to_owned(),
            };
            inner.rendered_keys.insert(key.clone());
            if let Some(row) = row_index {
                let rows = inner.rendered_rows.entry(key).or_default();
                if !rows.contains(&row) {
                    rows.push(row);
                }
            }
            inner.samples.push(RecordedChip {
                order,
                kind,
                canonical: canonical.to_owned(),
                url: url.to_owned(),
                bounds: b,
                mask: m,
                scroll_y,
                row_index,
            });
            changed = true;
        }
        if changed {
            inner.bump();
        }
    }

    /// Returns `true` when at least one complete chip for `key` was prepainted in the last frame.
    pub fn contains_rendered(&self, key: &LinkKey) -> bool {
        self.0.borrow().rendered_keys.contains(key)
    }

    /// Returns the distinct message row indices holding `key` in the last prepainted frame.
    pub fn rendered_rows_for(&self, key: &LinkKey) -> Vec<usize> {
        self.0
            .borrow()
            .rendered_rows
            .get(key)
            .cloned()
            .unwrap_or_default()
    }

    /// Returns deduplicated chips within `margin_px` of the visible viewport in reading order,
    /// adjusting recorded positions by `cur_scroll_y - sample.scroll_y` when panes are cached.
    pub fn near_links(
        &self,
        cur_scroll_y: f32,
        viewport_bounds: Option<Bounds<Pixels>>,
        margin_px: f32,
    ) -> Vec<VisibleLink> {
        let margin = if margin_px.is_finite() {
            margin_px.max(0.0)
        } else {
            0.0
        };
        let cur_y = finite_or_zero(cur_scroll_y);
        let vp_override = viewport_bounds.and_then(rect_f32);
        let inner = self.0.borrow();
        let mut hits: Vec<&RecordedChip> = Vec::new();
        for s in &inner.samples {
            let mask = vp_override
                .filter(|v| v[3] > v[1] && v[2] > v[0])
                .map(|v| [s.mask[0].max(v[0]), v[1], s.mask[2].min(v[2]), v[3]])
                .unwrap_or(s.mask);
            if mask[3] <= mask[1] || mask[2] <= mask[0] {
                continue;
            }
            let dy = cur_y - s.scroll_y;
            let top = s.bounds[1] + dy;
            let bottom = s.bounds[3] + dy;
            if bottom >= mask[1] - margin
                && top <= mask[3] + margin
                && s.bounds[2] >= mask[0] - margin
                && s.bounds[0] <= mask[2] + margin
            {
                hits.push(s);
            }
        }
        hits.sort_unstable_by_key(|s| s.order);
        let mut seen: HashSet<(LinkKind, &str)> = HashSet::with_capacity(hits.len());
        let mut out = Vec::with_capacity(hits.len());
        for s in hits {
            if seen.insert((s.kind, s.canonical.as_str())) {
                out.push(VisibleLink {
                    kind: s.kind,
                    canonical: s.canonical.clone(),
                    url: s.url.clone(),
                    row_index: s.row_index,
                });
            }
        }
        out
    }

    /// Inserts a synthetic chip sample (for deterministic unit tests without a GPUI window).
    #[cfg(test)]
    fn push_test_sample(&self, order: u64, canonical: &str, bounds: [f32; 4], row: usize) {
        let mut inner = self.0.borrow_mut();
        let kind = LinkKind::GitHubPr;
        let mask = [0.0, 100.0, 800.0, 500.0];
        let key = LinkKey {
            kind,
            canonical: canonical.to_owned(),
        };
        inner.rendered_keys.insert(key.clone());
        inner.rendered_rows.entry(key).or_default().push(row);
        inner.samples.push(RecordedChip {
            order,
            kind,
            canonical: canonical.to_owned(),
            url: canonical.to_owned(),
            bounds,
            mask,
            scroll_y: 0.0,
            row_index: Some(row),
        });
        inner.bump();
    }
}

fn finite_or_zero(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

fn rect_f32(bounds: Bounds<Pixels>) -> Option<[f32; 4]> {
    let (x, y) = (design(bounds.origin.x), design(bounds.origin.y));
    let (w, h) = (design(bounds.size.width), design(bounds.size.height));
    let (r, b) = (x + w, y + h);
    (x.is_finite() && y.is_finite() && r.is_finite() && b.is_finite() && w >= 0.0 && h >= 0.0)
        .then_some([x, y, r, b])
}

struct MessageLinkScope {
    row_index: Option<usize>,
    tail_url: Option<String>,
    held_tail: Option<Rc<Cell<bool>>>,
}

thread_local! {
    static SCOPE: RefCell<Option<MessageLinkScope>> = const { RefCell::new(None) };
}

struct ScopeGuard(Option<MessageLinkScope>);

impl Drop for ScopeGuard {
    fn drop(&mut self) {
        let _ = SCOPE.try_with(|s| s.replace(self.0.take()));
    }
}

/// Runs `f` with the current message row index and optional incomplete streaming trailing URL.
pub fn with_message_links<R>(
    row_index: Option<usize>,
    streaming_tail: Option<&str>,
    f: impl FnOnce() -> R,
) -> R {
    let next = MessageLinkScope {
        row_index,
        tail_url: streaming_tail.map(str::to_owned),
        held_tail: None,
    };
    let _guard = ScopeGuard(SCOPE.replace(Some(next)));
    f()
}

pub(crate) fn with_message_prose<R>(
    row_index: usize,
    content: &str,
    streaming: bool,
    f: impl FnOnce() -> R,
) -> R {
    let tail = streaming
        .then(|| incomplete_streaming_tail_url(content))
        .flatten();
    with_message_links(Some(row_index), tail, || {
        crate::markdown::parse_cache::with_syntax_cache(!streaming, f)
    })
}

/// Renders parsed markdown [`Block`] slices while tracking link-chip bounds in `bounds_sink`.
pub fn render_blocks_with_bounds(
    blocks: &[Block],
    id_prefix: &str,
    state: &TranscriptState,
    theme: &Theme,
    bounds_sink: Option<&ChipBoundsMap>,
    on_action: impl Fn(TranscriptAction, &mut Window, &mut App) + 'static,
) -> Div {
    let handler: ActionHandler = Rc::new(on_action);
    crate::markdown_render::render_blocks_with_handler(
        blocks,
        id_prefix,
        state,
        theme,
        &handler,
        bounds_sink,
    )
}

fn claim_chip_slot(url: &str) -> (Option<usize>, Option<Rc<Cell<bool>>>) {
    SCOPE.with_borrow_mut(|slot| {
        let Some(scope) = slot.as_mut() else {
            return (None, None);
        };
        if scope.tail_url.as_deref() == Some(url) {
            if let Some(prev) = scope.held_tail.take() {
                prev.set(true);
            }
            let flag = Rc::new(Cell::new(false));
            scope.held_tail = Some(Rc::clone(&flag));
            return (scope.row_index, Some(flag));
        }
        (scope.row_index, None)
    })
}

/// Returns the trailing `http://` or `https://` URL slice when `content` of a streaming
/// message ends mid-URL (not yet followed by whitespace or a closing delimiter).
///
/// Scans at most `512` bytes from the end of `content` so streaming cost stays `O(1)`.
pub fn incomplete_streaming_tail_url(content: &str) -> Option<&str> {
    let bytes = content.as_bytes();
    let &last = bytes.last()?;
    if last.is_ascii_whitespace()
        || matches!(
            last,
            b'<' | b'>'
                | b'"'
                | b'\''
                | b'`'
                | b'*'
                | b')'
                | b']'
                | b'|'
                | b','
                | b'.'
                | b';'
                | b':'
                | b'!'
                | b'?'
        )
    {
        return None;
    }
    let floor = bytes.len().saturating_sub(MAX_TAIL_SCAN_BYTES);
    let mut start = bytes.len();
    while start > floor {
        let b = bytes[start - 1];
        if b.is_ascii_whitespace()
            || matches!(
                b,
                b'<' | b'>' | b'"' | b'\'' | b'`' | b'*' | b'(' | b'[' | b'|'
            )
        {
            break;
        }
        start -= 1;
    }
    let tok = content.get(start..)?;
    (tok.starts_with("https://") || tok.starts_with("http://")).then_some(tok)
}

/// Non-intrusive `gpui::canvas` probe capturing its enclosing `relative()` chip's window-space
/// bounds for hover-card anchoring and near-viewport preview prefetching without blocking input.
pub(crate) fn chip_probe(
    chip_id: String,
    key: String,
    canonical: Option<String>,
    kind: LinkKind,
    sink: &ChipBoundsMap,
) -> Canvas<()> {
    let vis = sink.visibility();
    let (frame, order) = vis.register_render();
    let (row_index, complete_flag) = claim_chip_slot(&key);
    let sink = sink.clone();
    let probe = canvas(
        move |bounds, window, _| {
            let mask = window.content_mask().bounds;
            sink.record_chip(&chip_id, &key, canonical.as_deref(), bounds, mask);
            if complete_flag.as_ref().is_some_and(|f| !f.get()) {
                return;
            }
            if let Some(canon) = canonical.as_deref() {
                let meta = (frame, order, kind, row_index);
                vis.record_sample(meta, canon, &key, bounds, mask);
            }
        },
        |_, _, _, _| {},
    );
    // wings:allow-absolute: inset-0 canvas probe recording chip bounds for hover card anchor
    probe.absolute().inset_0()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incomplete_tail_url_holds_unterminated_and_releases_terminated() {
        let cases = [
            (
                "See https://github.com/acme/repo/pull/12",
                Some("https://github.com/acme/repo/pull/12"),
            ),
            (
                "See [PR](https://github.com/acme/repo/pull/12",
                Some("https://github.com/acme/repo/pull/12"),
            ),
            (
                "| https://linear.app/acme/issue/ENG-1",
                Some("https://linear.app/acme/issue/ENG-1"),
            ),
            ("See https://github.com/acme/repo/pull/123 ", None),
            ("See https://github.com/acme/repo/pull/123.", None),
            ("See [PR](https://github.com/acme/repo/pull/123)", None),
            ("See <https://github.com/acme/repo/pull/123>", None),
            ("| https://github.com/acme/repo/pull/123 |", None),
            ("See https://github.com/acme/repo/pull/123\nmore", None),
        ];
        for (input, want) in cases {
            assert_eq!(incomplete_streaming_tail_url(input), want, "{input:?}");
        }
        // Prefix scan cap keeps cost O(1) on huge messages.
        let mut huge = "a ".repeat(40_000);
        huge.push_str("https://github.com/acme/repo/pull/9");
        assert_eq!(
            incomplete_streaming_tail_url(&huge),
            Some("https://github.com/acme/repo/pull/9")
        );
    }

    #[test]
    fn near_links_dedups_in_reading_order_and_applies_scroll_delta() {
        let vis = LinkVisibility::default();
        // visible y: 100..500; with 200px margin: -100..700
        vis.push_test_sample(2, "o/r#2", [10.0, 200.0, 90.0, 220.0], 1);
        vis.push_test_sample(0, "o/r#1", [10.0, 120.0, 90.0, 140.0], 0);
        vis.push_test_sample(1, "o/r#1", [120.0, 120.0, 200.0, 140.0], 0);
        vis.push_test_sample(3, "o/r#3", [10.0, 690.0, 90.0, 710.0], 2);
        vis.push_test_sample(4, "o/r#4", [10.0, 750.0, 90.0, 770.0], 3);
        let keys = |sy: f32| -> Vec<String> {
            vis.near_links(sy, None, NEAR_VIEWPORT_MARGIN_PX)
                .into_iter()
                .map(|l| l.canonical)
                .collect()
        };
        assert_eq!(keys(0.0), vec!["o/r#1", "o/r#2", "o/r#3"]);
        // Scrolling down by 200px shifts chip bounds up by 200px (scroll_y = -200).
        assert_eq!(keys(-200.0), vec!["o/r#1", "o/r#2", "o/r#3", "o/r#4"]);
        // Duplicate earlier occurrence of the streaming tail is released once the later one arrives.
        let (f1, f2) = with_message_links(Some(0), Some("https://github.com/o/r/pull/12"), || {
            let (_, a) = claim_chip_slot("https://github.com/o/r/pull/12");
            let (_, b) = claim_chip_slot("https://github.com/o/r/pull/12");
            (a.unwrap(), b.unwrap())
        });
        assert!(f1.get(), "earlier identical URL must be marked complete");
        assert!(!f2.get(), "trailing URL must stay incomplete");
    }
}
