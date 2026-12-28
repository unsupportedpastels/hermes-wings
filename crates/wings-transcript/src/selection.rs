//! Transcript text-selection model, frame block registry, render scopes, and hit-testing.
use crate::model::{ReplyTo, ReplyToAuthor, TranscriptMessage};
use crate::selection_overlay::join_all_messages;
pub(crate) use crate::selection_overlay::point_in_bounds;
#[cfg(test)]
pub(crate) use crate::selection_overlay::{closest_index_in_line, word_bounds};
use crate::view::display_text::has_finite_non_neg_bounds;
use gpui::{
    Bounds, Hitbox, Hsla, Pixels, Point, ScrollHandle, ShapedLine, Task, Window, WrappedLineLayout,
};
use std::{cell::RefCell, collections::HashMap, fmt, ops::Range, rc::Rc, sync::Arc, time::Instant};

#[path = "selection_ext.rs"]
pub(crate) mod ext;
#[path = "selection_folds.rs"]
pub(crate) mod folds;
#[path = "selection_rebase.rs"]
pub(crate) mod rebase;
pub use crate::selection_overlay::link_menu::LinkMenuCaps;
pub(crate) use ext::extract_selected_text;
#[cfg(test)]
pub(crate) use ext::hit_test_nearest;
pub use rebase::SelectionLineage;
/// Canonical reading-order identity for one selectable text block within a transcript frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SelectionBlockId {
    pub msg_idx: usize,
    pub block_seq: u32,
}

/// One endpoint of a transcript text selection, stamped with its owning message ID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectionPoint {
    pub id: SelectionBlockId,
    pub msg_id: Arc<str>,
    pub byte: usize,
}

/// Structural block kind controlling intra-message separators during plain-text extraction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum BlockKind {
    #[default]
    Flow,
    CodeLine,
    TableCell {
        row: usize,
        col: usize,
    },
}

/// Window-space hit rectangle for a validated HTTP(S) or `mailto:` link in a selectable block.
#[derive(Clone)]
pub(crate) struct LinkHit {
    pub bounds: Bounds<Pixels>,
    pub url: Arc<str>,
}

/// Text-shaping metric used to map horizontal offsets to UTF-8 byte indices within a span.
#[derive(Clone)]
pub(crate) enum SpanMetric {
    Wrapped {
        layout: Arc<WrappedLineLayout>,
        local_range: Range<usize>,
        start_x: Pixels,
    },
    Shaped(Arc<ShapedLine>),
    Atomic,
}

/// Single visual line or inline-widget slice belonging to a [`SelectableBlock`].
#[derive(Clone)]
pub(crate) struct VisualSpan {
    pub origin: Point<Pixels>,
    pub line_height: Pixels,
    pub width: Pixels,
    pub text_range: Range<usize>,
    pub metric: SpanMetric,
}

/// One prepainted selectable block registered during the current frame.
pub(crate) struct SelectableBlock {
    pub id: SelectionBlockId,
    pub msg_idx: usize,
    pub msg_id: Arc<str>,
    pub author: ReplyToAuthor,
    pub can_reply: bool,
    pub is_reply_content: bool,
    pub kind: BlockKind,
    pub text: Arc<str>,
    pub bounds: Bounds<Pixels>,
    pub clip_mask: Bounds<Pixels>,
    pub hitbox: Option<Hitbox>,
    pub spans: Vec<VisualSpan>,
    pub links: Vec<LinkHit>,
}
/// Resolved right-click context menu payload anchored at `position`.
#[derive(Clone, Debug, PartialEq)]
pub struct TranscriptContextMenu {
    pub position: Point<Pixels>,
    pub reply: Option<ReplyTo>,
    pub selection_text: String,
    pub link_url: Option<String>,
}

#[derive(Default)]
pub(crate) struct SelectionInner {
    pub anchor: Option<SelectionPoint>,
    pub head: Option<SelectionPoint>,
    pub select_all: bool,
    pub pending_down: Option<(Point<Pixels>, SelectionPoint)>,
    pub dragging: bool,
    pub suppress_next_click: bool,
    pub granularity: ext::DragGranularity,
    pub anchor_span: Option<(SelectionPoint, SelectionPoint)>,
    pub cached_text: String,
    pub cached_state: ext::CacheState,
    pub folds: folds::FoldedNotes,
    pub pinned_blocks: Vec<ext::CachedBlock>,
    pub cached_messages: HashMap<usize, ext::CachedMessage>,
    pub unmounted_gap: Range<usize>,
    pub pending_unmounted_gap: Range<usize>,
    pub context_menu: Option<TranscriptContextMenu>,
    pub link_caps: crate::selection_overlay::link_menu::LinkMenuCaps,
    pub overlay_hitbox: Option<Hitbox>,
    pub host: ext::margin::HostHitboxes,
    pub viewport: Option<Bounds<Pixels>>,
    pub scroll_handle: Option<ScrollHandle>,
    pub last_drag_pos: Option<Point<Pixels>>,
    pub auto_scroll_dirty: bool,
    pub auto_scroll_gen: u64,
    pub auto_scroll_task: Option<Task<()>>,
    pub reply_highlight: Option<ext::ReplyHighlightPulse>,
    pub reply_highlight_gen: u64,
    pub reply_highlight_task: Option<Task<()>>,
    pub sealed: bool,
    pub blocks: Vec<SelectableBlock>,
    pub effects: crate::text_effect::EffectStore,
    pub find_marks: crate::find::marks::FindMarksStore,
    pub track: Option<rebase::SelectionTrack>,
}

impl fmt::Debug for SelectionInner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("SelectionInner")
            .field(&self.blocks.len())
            .finish()
    }
}

/// Shared interior-mutable transcript text-selection and context-menu state.
#[derive(Clone, Debug, Default)]
pub struct TranscriptSelection(pub(crate) Rc<RefCell<SelectionInner>>);

impl PartialEq for TranscriptSelection {
    fn eq(&self, other: &Self) -> bool {
        if Rc::ptr_eq(&self.0, &other.0) {
            return true;
        }
        let (a, b) = (self.0.borrow(), other.0.borrow());
        a.anchor == b.anchor
            && a.head == b.head
            && a.select_all == b.select_all
            && a.context_menu == b.context_menu
            && a.reply_highlight.as_ref().map(|p| &p.msg_id)
                == b.reply_highlight.as_ref().map(|p| &p.msg_id)
    }
}

impl SelectionInner {
    pub(crate) fn ordered_range(&self) -> Option<(&SelectionPoint, &SelectionPoint)> {
        let (a, b) = (self.anchor.as_ref()?, self.head.as_ref()?);
        let (ka, kb) = ((a.id, a.byte), (b.id, b.byte));
        (ka != kb).then_some(if ka < kb { (a, b) } else { (b, a) })
    }

    pub(crate) fn has_selection(&self) -> bool {
        self.select_all || self.ordered_range().is_some()
    }

    pub(crate) fn is_stale(&self) -> bool {
        let mismatch = |pt: &SelectionPoint| {
            self.blocks
                .binary_search_by_key(&pt.id, |b| b.id)
                .ok()
                .is_some_and(|i| self.blocks[i].msg_id != pt.msg_id)
        };
        self.ordered_range()
            .is_some_and(|(lo, hi)| mismatch(lo) || mismatch(hi))
    }

    pub(crate) fn stop_auto_scroll_timer(&mut self) -> Option<Task<()>> {
        self.auto_scroll_gen = self.auto_scroll_gen.wrapping_add(1);
        self.auto_scroll_task.take()
    }

    pub(crate) fn stop_auto_scroll(&mut self) -> Option<Task<()>> {
        (self.auto_scroll_dirty, self.last_drag_pos) = (false, None);
        self.stop_auto_scroll_timer()
    }

    pub(crate) fn has_pending_auto_scroll_hit(&self) -> bool {
        self.auto_scroll_dirty && self.last_drag_pos.is_some() && self.anchor.is_some()
    }

    pub(crate) fn finish_drag_state(&mut self) -> Option<Task<()>> {
        if self.has_pending_auto_scroll_hit() {
            return self.stop_auto_scroll_timer();
        }
        ext::clear_drag_state(self)
    }

    pub(crate) fn clear_reply_highlight_inner(&mut self) -> (bool, Option<Task<()>>) {
        self.reply_highlight_gen = self.reply_highlight_gen.wrapping_add(1);
        (
            self.reply_highlight.take().is_some(),
            self.reply_highlight_task.take(),
        )
    }

    pub(crate) fn clear_semantic(&mut self) -> bool {
        let changed = self.anchor.is_some()
            || self.head.is_some()
            || self.select_all
            || self.pending_down.is_some()
            || self.dragging
            || self.suppress_next_click
            || !self.cached_text.is_empty()
            || self.context_menu.is_some();
        (self.anchor, self.head, self.pending_down, self.context_menu) = (None, None, None, None);
        (self.select_all, self.dragging, self.suppress_next_click) = (false, false, false);
        self.cached_text.clear();
        self.cached_state = ext::CacheState::Unscoped;
        self.pinned_blocks.clear();
        self.cached_messages.clear();
        self.track = None;
        let _ = ext::clear_drag_state(self);
        changed
    }

    pub(crate) fn update_cached_text(&mut self) {
        ext::refresh_cached_text(self);
    }

    pub(crate) fn block_range(
        &self,
        id: SelectionBlockId,
        msg_id: &str,
        text: &str,
    ) -> Option<Range<usize>> {
        if self.select_all {
            return (!text.is_empty()).then_some(0..text.len());
        }
        let (lo, hi) = self.ordered_range()?;
        if id < lo.id
            || id > hi.id
            || (id == lo.id && lo.msg_id.as_ref() != msg_id)
            || (id == hi.id && hi.msg_id.as_ref() != msg_id)
            || self.is_stale()
        {
            return None;
        }
        let start = if id == lo.id {
            text.floor_char_boundary(lo.byte)
        } else {
            0
        };
        let end = if id == hi.id {
            text.floor_char_boundary(hi.byte)
        } else {
            text.len()
        };
        (start < end).then_some(start..end)
    }

    pub(crate) fn finish_non_drag_select(&mut self) {
        (self.select_all, self.dragging, self.suppress_next_click) = (false, false, true);
        (self.pending_down, self.context_menu) = (None, None);
        let _ = ext::clear_drag_state(self);
        self.update_cached_text();
    }
}

impl TranscriptSelection {
    /// Returns `true` when a non-empty text selection is active.
    pub fn has_selection(&self) -> bool {
        self.0.borrow().has_selection()
    }

    /// Returns `true` while a pointer drag selection gesture is in progress.
    pub fn is_dragging(&self) -> bool {
        self.0.borrow().dragging
    }

    /// Returns `true` when the transcript right-click context menu is open.
    pub fn has_context_menu(&self) -> bool {
        self.0.borrow().context_menu.is_some()
    }

    /// Extracts the currently selected plain text across mounted and unmounted messages.
    pub fn selected_text(&self, messages: &[TranscriptMessage]) -> String {
        extract_selected_text(&self.0.borrow(), messages)
    }

    /// Selects visible non-system, non-error message prose; returns `true` if changed.
    pub fn select_all(&self, messages: &[TranscriptMessage]) -> bool {
        let joined = join_all_messages(messages);
        if joined.is_empty() {
            return false;
        }
        let mut inner = self.0.borrow_mut();
        let changed =
            !inner.select_all || inner.cached_text != joined || inner.context_menu.is_some();
        inner.clear_semantic();
        inner.select_all = true;
        inner.cached_text = joined;
        changed
    }

    /// Dismisses the active right-click context menu; returns `true` if one was open.
    pub fn dismiss_context_menu(&self) -> bool {
        let mut inner = self.0.borrow_mut();
        inner.overlay_hitbox = None;
        inner.context_menu.take().is_some()
    }

    /// Clears all selection state, context menu, active highlight pulse, and frame registry.
    pub fn clear(&self) -> bool {
        let (changed, dropped) = {
            let mut inner = self.0.borrow_mut();
            let scroll = inner.stop_auto_scroll();
            let changed = inner.clear_semantic();
            (inner.overlay_hitbox, inner.sealed) = (None, false);
            inner.host.clear();
            inner.blocks.clear();
            let (pulse_changed, pulse_task) = inner.clear_reply_highlight_inner();
            (changed || pulse_changed, (scroll, pulse_task))
        };
        drop(dropped);
        changed
    }

    /// Registers (or clears) the scroll handle driven during drag-edge auto-scroll.
    pub fn set_scroll_handle(&self, scroll: Option<ScrollHandle>) {
        let dropped = {
            let mut inner = self.0.borrow_mut();
            let task = scroll
                .is_none()
                .then(|| ext::detach_scroll_handle(&mut inner))
                .flatten();
            inner.scroll_handle = scroll;
            task
        };
        drop(dropped);
    }

    /// Arms a one-shot `JumpToReply` highlight pulse on `msg_id` (no-op if empty).
    pub fn pulse_reply_target(&self, msg_id: impl Into<Arc<str>>) -> bool {
        ext::arm_reply_highlight(self, msg_id.into(), None)
    }

    /// Arms a one-shot `JumpToReply` highlight pulse stamped at `now`.
    pub fn pulse_reply_target_at(&self, msg_id: impl Into<Arc<str>>, now: Instant) -> bool {
        ext::arm_reply_highlight(self, msg_id.into(), Some(now))
    }

    /// Returns the message ID of the currently armed reply-jump highlight pulse, if any.
    pub fn reply_highlight_target(&self) -> Option<Arc<str>> {
        self.0
            .borrow()
            .reply_highlight
            .as_ref()
            .map(|p| Arc::clone(&p.msg_id))
    }

    /// Returns the normalized pulse intensity in `0.0..=1.0` at `now` (`0.0` when idle/expired).
    pub fn reply_highlight_intensity(&self, now: Instant) -> f32 {
        ext::reply_highlight_intensity(&self.0.borrow(), now)
    }

    /// Clears any active `JumpToReply` highlight pulse; returns `true` if one was active.
    pub fn clear_reply_highlight(&self) -> bool {
        let (changed, dropped) = self.0.borrow_mut().clear_reply_highlight_inner();
        drop(dropped);
        changed
    }

    #[doc(hidden)]
    pub fn debug_is_auto_scrolling(&self) -> bool {
        self.0.borrow().auto_scroll_task.is_some()
    }

    #[doc(hidden)]
    pub fn debug_has_reply_highlight_task(&self) -> bool {
        self.0.borrow().reply_highlight_task.is_some()
    }

    pub(crate) fn begin_prepaint(&self, viewport: Bounds<Pixels>) {
        let mut inner = self.0.borrow_mut();
        ext::snapshot_endpoint_blocks(&mut inner);
        inner.unmounted_gap = inner.pending_unmounted_gap.clone();
        inner.blocks.clear();
        inner.effects.begin_frame();
        inner.find_marks.begin_prepaint();
        inner.overlay_hitbox = None;
        inner.host.clear();
        inner.viewport = has_finite_non_neg_bounds(viewport).then_some(viewport);
        inner.sealed = false;
    }
    pub(crate) fn seal_prepaint(&self) {
        let dropped = ext::seal_prepaint(&mut self.0.borrow_mut());
        drop(dropped);
    }
    pub(crate) fn register_block(&self, block: SelectableBlock, sticky: bool) {
        let mut inner = self.0.borrow_mut();
        if !inner.sealed {
            inner.blocks.push(block);
        } else if sticky {
            inner.effects.note_sticky(&block);
            match inner.blocks.binary_search_by_key(&block.id, |b| b.id) {
                Ok(idx) => {
                    let dst = &mut inner.blocks[idx];
                    (dst.bounds, dst.clip_mask, dst.hitbox, dst.spans, dst.links) = (
                        block.bounds,
                        block.clip_mask,
                        block.hitbox,
                        block.spans,
                        block.links,
                    );
                }
                Err(idx) => inner.blocks.insert(idx, block),
            }
        }
    }

    pub(crate) fn context_menu(&self) -> Option<TranscriptContextMenu> {
        self.0.borrow().context_menu.clone()
    }

    pub(crate) fn set_overlay_hitbox(&self, hitbox: Hitbox) {
        self.0.borrow_mut().overlay_hitbox = Some(hitbox);
    }

    pub(crate) fn overlay_hovered(&self, window: &Window) -> bool {
        self.0
            .borrow()
            .overlay_hitbox
            .as_ref()
            .is_some_and(|hb| hb.is_hovered(window))
    }

    pub(crate) fn contains_viewport_point(&self, pos: Point<Pixels>) -> bool {
        self.0
            .borrow()
            .viewport
            .is_some_and(|vp| point_in_bounds(pos, vp))
    }

    #[doc(hidden)]
    pub fn debug_block_bounds(&self) -> Vec<(SelectionBlockId, String, Bounds<Pixels>)> {
        let g = self.0.borrow();
        g.blocks
            .iter()
            .map(|b| (b.id, b.text.to_string(), b.bounds))
            .collect()
    }

    #[doc(hidden)]
    pub fn debug_context_menu(&self) -> Option<TranscriptContextMenu> {
        self.context_menu()
    }

    #[doc(hidden)]
    pub fn debug_link_bounds(&self) -> Vec<(String, Bounds<Pixels>)> {
        let g = self.0.borrow();
        g.blocks
            .iter()
            .flat_map(|b| b.links.iter().map(|l| (l.url.to_string(), l.bounds)))
            .collect()
    }
}

/// Binding captured by a selectable text element during `render`.
#[derive(Clone)]
pub(crate) struct SelectionBinding {
    pub state: TranscriptSelection,
    pub selection_bg: Hsla,
    pub id: SelectionBlockId,
    pub msg_idx: usize,
    pub msg_id: Arc<str>,
    pub author: ReplyToAuthor,
    pub can_reply: bool,
    pub is_reply_content: bool,
    pub is_sticky: bool,
    pub kind: BlockKind,
}

impl SelectionBinding {
    pub(crate) fn can_register(&self) -> bool {
        self.is_sticky || !self.state.0.borrow().sealed
    }

    pub(crate) fn range_for(&self, text: &str) -> Option<Range<usize>> {
        let inner = self.state.0.borrow();
        if inner.select_all && !self.is_reply_content {
            return None;
        }
        inner.block_range(self.id, &self.msg_id, text)
    }

    pub(crate) fn register(
        &self,
        text: Arc<str>,
        bounds: Bounds<Pixels>,
        clip_mask: Bounds<Pixels>,
        hitbox: Hitbox,
        spans: Vec<VisualSpan>,
        links: Vec<LinkHit>,
    ) {
        self.state.register_block(
            SelectableBlock {
                id: self.id,
                msg_idx: self.msg_idx,
                msg_id: Arc::clone(&self.msg_id),
                author: self.author,
                can_reply: self.can_reply,
                is_reply_content: self.is_reply_content,
                kind: self.kind,
                text,
                bounds,
                clip_mask,
                hitbox: Some(hitbox),
                spans,
                links,
            },
            self.is_sticky,
        );
    }
}

struct ActiveMessage {
    msg_idx: usize,
    msg_id: Arc<str>,
    author: ReplyToAuthor,
    can_reply: bool,
    is_reply_content: bool,
    kind: BlockKind,
    next_seq: u32,
}

#[cfg(not(test))]
type SeqKey = usize;
#[cfg(not(test))]
fn seq_key(msg_idx: usize) -> SeqKey {
    msg_idx
}
#[cfg(test)]
use ext_tests::{SeqKey, seq_key};

struct ActiveTranscript {
    state: TranscriptSelection,
    selection_bg: Hsla,
    msg: Option<ActiveMessage>,
    suppressed: bool,
    sticky_mode: bool,
    sticky_user_ids: Vec<(Arc<str>, usize)>,
    next_seqs: HashMap<SeqKey, u32>,
}

thread_local! {
    static ACTIVE_SCOPE: RefCell<Option<ActiveTranscript>> = const { RefCell::new(None) };
}

enum ScopeRestore {
    None,
    Transcript(Option<ActiveTranscript>),
    Message(Option<ActiveMessage>),
    ReplyContent(bool),
    Suppressed(bool),
    BlockKind(BlockKind),
}

struct ScopeGuard(ScopeRestore);
impl Drop for ScopeGuard {
    fn drop(&mut self) {
        let restore = std::mem::replace(&mut self.0, ScopeRestore::None);
        let _ = ACTIVE_SCOPE.try_with(|cell| {
            let Ok(mut slot) = cell.try_borrow_mut() else {
                return;
            };
            match (restore, slot.as_mut()) {
                (ScopeRestore::Transcript(prev), _) => *slot = prev,
                (ScopeRestore::Message(prev), Some(s)) => {
                    if let Some(done) = std::mem::replace(&mut s.msg, prev)
                        && !s.sticky_mode
                        && done.next_seq > 0
                    {
                        s.next_seqs
                            .entry(seq_key(done.msg_idx))
                            .and_modify(|seq| *seq = (*seq).max(done.next_seq))
                            .or_insert(done.next_seq);
                    }
                }
                (ScopeRestore::Suppressed(prev), Some(s)) => s.suppressed = prev,
                (ScopeRestore::ReplyContent(prev), Some(s)) => {
                    if let Some(m) = s.msg.as_mut() {
                        m.is_reply_content = prev;
                    }
                }
                (ScopeRestore::BlockKind(prev), Some(s)) => {
                    if let Some(m) = s.msg.as_mut() {
                        m.kind = prev;
                    }
                }
                _ => {}
            }
        });
    }
}

fn with_scope<R>(
    enter: impl FnOnce(&mut Option<ActiveTranscript>) -> ScopeRestore,
    f: impl FnOnce() -> R,
) -> R {
    let _guard = ScopeGuard(ACTIVE_SCOPE.with(|cell| enter(&mut cell.borrow_mut())));
    f()
}

fn enter_transcript<R>(
    state: &TranscriptSelection,
    selection_bg: Hsla,
    sticky_user_ids: Option<&[(Arc<str>, usize)]>,
    f: impl FnOnce() -> R,
) -> R {
    let next = ActiveTranscript {
        state: state.clone(),
        selection_bg,
        msg: None,
        suppressed: false,
        sticky_mode: sticky_user_ids.is_some(),
        sticky_user_ids: sticky_user_ids.map(<[_]>::to_vec).unwrap_or_default(),
        next_seqs: HashMap::new(),
    };
    with_scope(|s| ScopeRestore::Transcript(s.replace(next)), f)
}

pub(crate) fn active_state() -> Option<TranscriptSelection> {
    ACTIVE_SCOPE.with(|c| c.borrow().as_ref().map(|s| s.state.clone()))
}
pub fn with_transcript_selection<R>(
    state: &TranscriptSelection,
    selection_bg: Hsla,
    f: impl FnOnce() -> R,
) -> R {
    enter_transcript(state, selection_bg, None, f)
}
pub(crate) fn with_sticky_selection<R>(
    state: &TranscriptSelection,
    selection_bg: Hsla,
    sticky_user_ids: &[(Arc<str>, usize)],
    f: impl FnOnce() -> R,
) -> R {
    enter_transcript(state, selection_bg, Some(sticky_user_ids), f)
}

fn push_message(
    scope: &mut ActiveTranscript,
    msg_idx: usize,
    msg_id: &str,
    author: ReplyToAuthor,
    can_reply: bool,
    is_reply_content: bool,
) -> ScopeRestore {
    let next_seq = if scope.sticky_mode {
        0
    } else {
        scope.next_seqs.get(&seq_key(msg_idx)).copied().unwrap_or(0)
    };
    ScopeRestore::Message(scope.msg.replace(ActiveMessage {
        msg_idx,
        msg_id: Arc::from(msg_id),
        author,
        can_reply,
        is_reply_content,
        kind: BlockKind::Flow,
        next_seq,
    }))
}

pub(crate) fn with_sticky_user_scope<R>(
    prefix: &str,
    msg: &TranscriptMessage,
    f: impl FnOnce() -> R,
) -> R {
    with_scope(
        |s| {
            let Some(sc) = s.as_mut().filter(|sc| sc.sticky_mode && sc.msg.is_none()) else {
                return ScopeRestore::None;
            };
            let idx = prefix
                .strip_prefix("sticky-msg-")
                .and_then(|r| r.split('-').next()?.parse().ok())
                .or_else(|| {
                    sc.sticky_user_ids
                        .iter()
                        .find(|(id, _)| !msg.id.is_empty() && id.as_ref() == msg.id)
                        .map(|(_, i)| *i)
                });
            let can = !msg.streaming && !msg.id.is_empty() && msg.error_card.is_none();
            idx.map_or(ScopeRestore::None, |i| {
                push_message(sc, i, &msg.id, ReplyToAuthor::User, can, false)
            })
        },
        f,
    )
}

pub fn with_message_scope<R>(
    msg_idx: usize,
    msg_id: &str,
    author: ReplyToAuthor,
    can_reply: bool,
    is_reply_content: bool,
    f: impl FnOnce() -> R,
) -> R {
    with_scope(
        |s| match s.as_mut() {
            Some(sc) => push_message(sc, msg_idx, msg_id, author, can_reply, is_reply_content),
            None => ScopeRestore::None,
        },
        f,
    )
}

pub(crate) fn with_reply_content<R>(enabled: bool, f: impl FnOnce() -> R) -> R {
    with_scope(
        |s| match s.as_mut().and_then(|t| t.msg.as_mut()) {
            Some(m) => {
                ScopeRestore::ReplyContent(std::mem::replace(&mut m.is_reply_content, enabled))
            }
            None => ScopeRestore::None,
        },
        f,
    )
}

pub(crate) fn with_block_kind<R>(kind: BlockKind, f: impl FnOnce() -> R) -> R {
    with_scope(
        |s| match s.as_mut().and_then(|t| t.msg.as_mut()) {
            Some(m) => ScopeRestore::BlockKind(std::mem::replace(&mut m.kind, kind)),
            None => ScopeRestore::None,
        },
        f,
    )
}

pub(crate) fn without_selection<R>(f: impl FnOnce() -> R) -> R {
    with_scope(
        |s| match s.as_mut() {
            Some(t) => ScopeRestore::Suppressed(std::mem::replace(&mut t.suppressed, true)),
            None => ScopeRestore::None,
        },
        f,
    )
}

pub(crate) fn take_binding() -> Option<SelectionBinding> {
    ACTIVE_SCOPE.with(|cell| {
        let mut slot = cell.borrow_mut();
        let scope = slot.as_mut()?;
        let msg = (!scope.suppressed)
            .then_some(scope.msg.as_mut())
            .flatten()?;
        if msg.next_seq == u32::MAX {
            return None;
        }
        let block_seq = msg.next_seq;
        msg.next_seq += 1;
        Some(SelectionBinding {
            state: scope.state.clone(),
            selection_bg: scope.selection_bg,
            id: SelectionBlockId {
                msg_idx: msg.msg_idx,
                block_seq,
            },
            msg_idx: msg.msg_idx,
            msg_id: Arc::clone(&msg.msg_id),
            author: msg.author,
            can_reply: msg.can_reply,
            is_reply_content: msg.is_reply_content,
            is_sticky: scope.sticky_mode,
            kind: msg.kind,
        })
    })
}
#[cfg(test)]
#[path = "selection_ext_tests.rs"]
mod ext_tests;
#[cfg(test)]
#[path = "selection_tests.rs"]
mod tests;
