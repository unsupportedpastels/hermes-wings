//! The messages of an open group chat and the rows of the members at work, as views of their
//! own (Desktop plugins/hermes-bots/{canonical-group-history,canonical-group-activity}.tsx).
//!
//! Long rooms reuse `wings_transcript::windowing` (`WindowMetrics` + `render_windowed_rows`) so
//! only visible rows and overscan are built, remembered heights and reading position persist across
//! room switches, and selection projection updates incrementally when `active.events` changes
//! instead of rebuilding on every render, drag move, or copy shortcut.

use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;
use wings_ui::scale::{design, device_scale, px};

use gpui::{
    AnyElement, App, AppContext, Bounds, Context, Div, Entity, IntoElement, ParentElement, Pixels,
    Point, Render, SharedString, StyleRefinement, Styled, Subscription, WeakEntity, Window, canvas,
    div, prelude::FluentBuilder, size,
};
use wings_i18n::generated::strings;
use wings_protocol::core::history::timeline::Scope;
use wings_protocol::groups::members::EVENT_ROOM_MEMBERS_CHANGED;
use wings_protocol::groups_room::{
    CanonicalRoomEvent, EVENT_ROOM_DISBANDED, EVENT_ROOM_STOP_REQUESTED, EVENT_TURN_DEFERRED,
    GROUP_ROOM_MAX_RETAINED_EVENTS, parse_room_event_text,
};
use wings_protocol::groups_status::RoomLog;
use wings_tokens::generated::{colors, font_size, spacing};
use wings_transcript::model::{MessageRole, TranscriptMessage, TranscriptState};
use wings_transcript::selection::SelectionLineage;
use wings_transcript::windowing::{
    BLOCK_THRESHOLD, RestoreOutcome, Viewport, render_windowed_rows,
};
use wings_transcript::{SelectionHost, TranscriptSelection, with_transcript_selection};
use wings_ui::Theme;
use wings_ui::icon::spinner;

use super::super::room::{ActiveGroupRoom, Pauses};
use super::rows::{make_action_callback, render_event};
use super::{PrevRow, STAGE_MAX_W, ViewCtx, activity, col, row, row_top_gap, view_ctx};
use crate::workspace::WingsWorkspace as Ws;

const DEFAULT_VP_H_PX: f32 = 720.0;

fn selection_active(sel: &TranscriptSelection) -> bool {
    sel.has_selection() || sel.is_dragging() || sel.has_context_menu()
}

type EventEdge = (u64, Option<String>);
type EventsKey = (usize, Option<EventEdge>, Option<EventEdge>, u64);
type SliceKey = Option<(usize, usize, usize, usize)>;

fn edge_of(ev: &CanonicalRoomEvent) -> EventEdge {
    (ev.seq, ev.event_id.clone())
}

fn events_key(events: &[CanonicalRoomEvent], room_gen: u64) -> EventsKey {
    (
        events.len(),
        events.first().map(edge_of),
        events.last().map(edge_of),
        room_gen,
    )
}

fn project_event(ev: &CanonicalRoomEvent) -> TranscriptMessage {
    let id = ev
        .event_id
        .clone()
        .unwrap_or_else(|| format!("seq-{}", ev.seq));
    if !ev.is_message() {
        return TranscriptMessage {
            id,
            role: MessageRole::System,
            ..Default::default()
        };
    }
    TranscriptMessage {
        id,
        role: if ev.is_user_message() {
            MessageRole::User
        } else {
            MessageRole::Assistant
        },
        content: parse_room_event_text(ev),
        ..Default::default()
    }
}

fn room_lineage(active: &ActiveGroupRoom) -> SelectionLineage {
    let epoch = active.state_meta.authority_epoch.unwrap_or(0);
    SelectionLineage::Live {
        owner: (active.room_gen, 0),
        scope: Scope::for_room(
            &active.connection_id,
            &active.profile,
            &active.room_id,
            active.room_gen,
            epoch,
        ),
    }
}

/// Cached 1:1 projection of `ActiveGroupRoom::events` into `TranscriptState` so `WindowMetrics`
/// and `TranscriptSelection` share one incrementally updated representation.
pub(crate) struct RoomProjection {
    pub(super) state: TranscriptState,
    key: Option<EventsKey>,
}

impl Default for RoomProjection {
    fn default() -> Self {
        let mut state = TranscriptState::default();
        // Group rooms do not display the one-to-one sticky prompt header.
        state.prompt_ui.unpinned = true;
        Self { state, key: None }
    }
}

impl RoomProjection {
    pub(super) fn sync(&mut self, active: &ActiveGroupRoom) -> bool {
        let events = &active.events;
        let next = events_key(events, active.room_gen);
        if self.key.as_ref() == Some(&next) {
            return false;
        }
        // At the log cap a new tail evicts rows at the front. The painted
        // block indices still refer to the old projection, not active.events.
        if events.len() == GROUP_ROOM_MAX_RETAINED_EVENTS
            && let Some((_, Some((first, _)), _, _)) = &self.key
            && events[0].seq > *first
            && active.pending_scroll.get().is_none()
            && !active.scroll.is_following()
            && let Some((idx, y)) = anchor_position(active)
            && let Some(old) = self.state.messages.get(idx)
        {
            let anchor = events.iter().find(|e| match &e.event_id {
                Some(id) => *id == old.id,
                None => format!("seq-{}", e.seq) == old.id,
            });
            let (seq, top) = anchor.map_or((events[0].seq, 0.0), |e| (e.seq, y));
            active.pending_anchor.set(Some((seq, top)));
            active
                .pending_scroll
                .set(Some(active.scroll.saved_offset()));
            active.metrics.clear();
        }
        let prev = self.key.take();
        if let Some((prev_len, prev_first, prev_last, prev_gen)) = prev
            && prev_gen == active.room_gen
            && prev_len > 0
            && events.len() > prev_len
        {
            let added = events.len() - prev_len;
            if next.1 == prev_first && prev_last.as_ref() == Some(&edge_of(&events[prev_len - 1])) {
                wings_ui::work::count(|w| w.rows_projected += added as u64);
                let tail = events[prev_len..].iter().map(project_event);
                self.state.messages.edit_from(prev_len).extend(tail);
                self.key = Some(next);
                return true;
            }
            if next.2 == prev_last && prev_first.as_ref() == Some(&edge_of(&events[added])) {
                wings_ui::work::count(|w| w.rows_projected += added as u64);
                let head: Vec<TranscriptMessage> =
                    events[..added].iter().map(project_event).collect();
                self.state.messages.replace_head(0, head);
                self.key = Some(next);
                return true;
            }
        }
        wings_ui::work::count(|w| w.rows_projected += events.len() as u64);
        let list = self.state.messages.edit_from(0);
        list.clear();
        list.extend(events.iter().map(project_event));
        self.key = Some(next);
        true
    }
}

fn reconcile_selection(active: &ActiveGroupRoom, state: &TranscriptState) {
    if active.selection.has_tracked_range() {
        if active.events.len() == GROUP_ROOM_MAX_RETAINED_EVENTS {
            active
                .selection
                .reconcile_rolling_room(&state.messages, room_lineage(active));
        } else {
            active
                .selection
                .reconcile_messages(&state.messages, room_lineage(active));
        }
    }
}

/// Runs `f` against the cached `TranscriptMessage` slice aligned 1:1 with `active.events`
/// (re-projecting only if `active.events` changed).
pub(crate) fn with_selection_messages<R>(
    active: &ActiveGroupRoom,
    f: impl FnOnce(&[TranscriptMessage]) -> R,
) -> R {
    let mut proj = active.projection.borrow_mut();
    proj.sync(active);
    reconcile_selection(active, &proj.state);
    f(&proj.state.messages)
}

fn fallback_dims(window: Option<&Window>) -> (Pixels, Pixels) {
    let Some(w) = window else {
        return (px(STAGE_MAX_W), px(DEFAULT_VP_H_PX));
    };
    let sz = w.viewport_size();
    let usable_w = (design(sz.width) - 2.0 * spacing::PORTAL_COLUMN_CONVERSATION_GUTTER)
        .clamp(320.0, STAGE_MAX_W);
    let usable_h = design(sz.height).max(320.0);
    (px(usable_w), px(usable_h))
}

/// Captures `(event_seq, row_top_in_viewport_px)` for the first visible message when leaving a
/// room so re-entry can land on the exact message even if events arrive in parts or width changed.
pub(in super::super) fn capture_anchor(active: &ActiveGroupRoom) -> Option<(u64, f32)> {
    let (idx, y) = anchor_position(active)?;
    Some((active.events.get(idx)?.seq, y))
}

fn anchor_position(active: &ActiveGroupRoom) -> Option<(usize, f32)> {
    let vp = active.scroll.handle().bounds();
    if design(vp.size.height) <= 0.0 {
        return None;
    }
    let (msg_idx, top_y) = active
        .selection
        .debug_block_bounds()
        .into_iter()
        .filter(|(_, _, b)| b.bottom() > vp.top() + px(1.0) && b.top() < vp.bottom())
        .map(|(id, _, b)| (id.msg_idx, design(b.top() - vp.top())))
        .min_by(|a, b| a.1.total_cmp(&b.1))?;
    let anchor_y = if active.events.len() >= BLOCK_THRESHOLD && !active.metrics.is_empty() {
        active.metrics.row_top_offset(msg_idx) + design(active.scroll.handle().offset().y)
    } else {
        top_y
    };
    Some((msg_idx, anchor_y))
}

/// Applies `pending_scroll` / `pending_heights` once `active.events` contains the saved anchor
/// (or loading completes). Returns `true` while a non-bottom restore is still waiting for events.
fn restore_pending(
    active: &ActiveGroupRoom,
    state: &TranscriptState,
    col_w: Pixels,
    col_h: Pixels,
    scale: f32,
) -> bool {
    let Some((y, following)) = active.pending_scroll.get() else {
        return false;
    };
    if active.events.is_empty() {
        return !following;
    }
    let anchor = active.pending_anchor.get();
    if !following
        && active.loading
        && let Some((seq, _)) = anchor
        && let (Some(first), Some(last)) = (active.events.first(), active.events.last())
        && (seq < first.seq || seq > last.seq)
    {
        return true;
    }
    let _ = active.pending_scroll.take();
    let _ = active.pending_anchor.take();
    let saved_heights = active.pending_heights.borrow_mut().take();
    let mut restored_heights = false;
    if let Some(saved) = saved_heights
        && active.events.len() >= BLOCK_THRESHOLD
    {
        if !active.metrics.is_empty() {
            active.metrics.clear();
        }
        let bounds = Bounds::new(Point::default(), size(col_w, col_h));
        restored_heights = !matches!(
            active
                .metrics
                .restore_saved_heights(&saved, state, bounds, scale, 0, None),
            RestoreOutcome::Rejected
        );
    }
    if following {
        active.scroll.restore_offset(y, true);
        return false;
    }
    if active.events.len() >= BLOCK_THRESHOLD {
        if !restored_heights {
            active.metrics.seed_estimated_heights(col_w, state);
        }
        if let Some((seq, anchor_y)) = anchor
            && let Some(idx) = active.events.iter().position(|e| e.seq >= seq)
        {
            let target_top = (active.metrics.row_top_offset(idx) - anchor_y).max(0.0);
            active.scroll.restore_offset(-px(target_top), false);
            active.metrics.arm_row_hold(idx, false);
            return false;
        }
    }
    active.scroll.restore_offset(y, false);
    false
}

fn slice_key(active: &ActiveGroupRoom, vp: Viewport) -> SliceKey {
    let w = active.metrics.peek_window_slice(active.events.len(), vp)?;
    Some((
        w.visible.start,
        w.visible.end,
        w.unmeasured.start,
        w.unmeasured.end,
    ))
}

/// What the messages were drawn from that can change without a notice.
#[derive(Clone)]
struct Drawn {
    log: Rc<RoomLog>,
    pauses: Rc<Pauses>,
    events: EventsKey,
    flags: [bool; 7],
    link_caps: wings_transcript::selection::LinkMenuCaps,
    day: i64,
    theme: Theme,
    scale_key: u64,
    chrome_key: (bool, bool, i32),
    stage_w: i32,
    win_w: Option<i32>,
    slice: SliceKey,
}

impl Drawn {
    fn of(vc: &ViewCtx<'_>, fallback_w: Pixels, fallback_h: Pixels, stage_w: i32) -> Self {
        let active = vc.active;
        let windowed = active.events.len() >= wings_transcript::windowing::BLOCK_THRESHOLD;
        let (win_w, slice) = if windowed {
            let vp = active.scroll.viewport(fallback_w, fallback_h);
            (
                Some(design(vp.size.width).round() as i32),
                slice_key(active, vp),
            )
        } else {
            (None, None)
        };
        Self {
            log: Rc::clone(&vc.log),
            pauses: Rc::clone(&vc.pauses),
            events: events_key(&active.events, active.room_gen),
            flags: [
                active.loading,
                active.action_busy,
                active.stopping,
                vc.online,
                vc.downloading,
                selection_active(&active.selection),
                active.unsupported_notice.is_some(),
            ],
            link_caps: vc.link_caps,
            day: vc.ref_epoch_s,
            theme: *vc.theme,
            scale_key: {
                use std::hash::{Hash, Hasher};
                let mut h = std::collections::hash_map::DefaultHasher::new();
                wings_ui::scale::cache_key().hash(&mut h);
                h.finish()
            },
            chrome_key: vc.chrome_key,
            stage_w,
            win_w,
            slice,
        }
    }

    fn same(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.log, &other.log)
            && Rc::ptr_eq(&self.pauses, &other.pauses)
            && self.events == other.events
            && (
                self.flags,
                self.link_caps,
                self.day,
                self.theme,
                self.scale_key,
                self.chrome_key,
                self.stage_w,
                self.win_w,
                self.slice,
            ) == (
                other.flags,
                other.link_caps,
                other.day,
                other.theme,
                other.scale_key,
                other.chrome_key,
                other.stage_w,
                other.win_w,
                other.slice,
            )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    History,
    Typing,
}

pub(crate) struct RoomPart {
    ws: WeakEntity<Ws>,
    part: Part,
    /// Explicitly invalidated (or changed since last draw).
    due: Cell<bool>,
    drawn: RefCell<Option<Drawn>>,
    height: Rc<Cell<Option<Pixels>>>,
    last_slice: Cell<SliceKey>,
    last_fallback: Cell<(Pixels, Pixels, i32)>,
    /// Tracks the room incarnation last rendered below `BLOCK_THRESHOLD` so crossing `31 -> 32`
    /// measures real row heights in one full pass instead of substituting `64 px` guesses.
    saw_small_gen: Cell<Option<u64>>,
    #[cfg(test)]
    pub(crate) builds: usize,
    _sub: Option<Subscription>,
}

impl RoomPart {
    pub(crate) fn history(cx: &mut Context<Ws>) -> Entity<Self> {
        Self::new(Part::History, cx)
    }

    pub(crate) fn typing(cx: &mut Context<Ws>) -> Entity<Self> {
        Self::new(Part::Typing, cx)
    }

    fn new(part: Part, cx: &mut Context<Ws>) -> Entity<Self> {
        let ws = cx.entity();
        cx.new(|cx| Self {
            ws: ws.downgrade(),
            part,
            due: Cell::new(true),
            drawn: RefCell::default(),
            height: Rc::default(),
            last_slice: Cell::default(),
            last_fallback: Cell::new((px(STAGE_MAX_W), px(DEFAULT_VP_H_PX), 0)),
            saw_small_gen: Cell::default(),
            #[cfg(test)]
            builds: 0,
            _sub: (part == Part::History).then(|| {
                cx.observe(&ws, |part: &mut Self, ws, cx| {
                    let ws_ref = ws.read(cx);
                    let theme = ws_ref.theme;
                    let (fw, fh, sw) = part.last_fallback.get();
                    let changed = view_ctx(ws_ref, &theme, cx).is_none_or(|vc| {
                        let now = Drawn::of(&vc, fw, fh, sw);
                        now.flags[5]
                            || vc.active.metrics.take_needs_remeasure()
                            || vc.active.metrics.has_pending_resize()
                            || part
                                .drawn
                                .borrow()
                                .as_ref()
                                .is_none_or(|prev| !prev.same(&now))
                    });
                    if changed {
                        part.due.set(true);
                        cx.notify();
                    }
                })
            }),
        })
    }

    pub(crate) fn invalidate(&mut self, cx: &mut Context<Self>) {
        self.due.set(true);
        cx.notify();
    }

    /// Returns `true` when scrolling moved the visible window slice or metrics requested a remeasure.
    pub(crate) fn scroll_window_changed(&self, active: &ActiveGroupRoom, window: &Window) -> bool {
        let (fw, fh) = fallback_dims(Some(window));
        let vp = active.scroll.viewport(fw, fh);
        active.metrics.take_needs_remeasure() || slice_key(active, vp) != self.last_slice.get()
    }
}

impl Render for RoomPart {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.due.set(false);
        #[cfg(test)]
        {
            self.builds += 1;
        }
        let part = self.part;
        let last_slice = &mut self.last_slice;
        let saw_small_gen = &self.saw_small_gen;
        let rows = self.ws.update(cx, |ws, cx| {
            let theme = ws.theme;
            let vc = view_ctx(ws, &theme, cx)?;
            Some(match part {
                Part::History => {
                    let active = vc.active;
                    let sel = &active.selection;
                    sel.set_link_menu_caps(vc.link_caps);
                    let scale = device_scale(window);
                    active.last_scale.set(scale);
                    sel.set_scroll_handle(Some(active.scroll.handle().clone()));
                    let (fw, fh) = fallback_dims(Some(window));
                    let mut proj = active.projection.borrow_mut();
                    proj.sync(active);
                    // Room Markdown shares link previews and code disclosure with the shell,
                    // never the hidden chat's image IDs or attachment labels.
                    let state = &mut proj.state;
                    state.pr_previews.clone_from(&vc.transcript.pr_previews);
                    state
                        .linear_previews
                        .clone_from(&vc.transcript.linear_previews);
                    state
                        .expanded_code_blocks
                        .clone_from(&vc.transcript.expanded_code_blocks);
                    let vc = ViewCtx {
                        transcript: &proj.state,
                        ..vc
                    };
                    reconcile_selection(active, &proj.state);
                    let initial_vp = active.scroll.viewport(fw, fh);
                    let waiting_restore = restore_pending(
                        active,
                        &proj.state,
                        initial_vp.size.width,
                        initial_vp.size.height,
                        scale,
                    );
                    if !waiting_restore {
                        let added = active.metrics.absorb_older(&proj.state.messages);
                        if added > 0.0 {
                            active.scroll.shift_for_prepend(added);
                        }
                    }
                    let len = active.events.len();
                    let seed_cold = if len == 0 {
                        saw_small_gen.set(None);
                        true
                    } else if len < BLOCK_THRESHOLD {
                        saw_small_gen.set(Some(active.room_gen));
                        true
                    } else if saw_small_gen.get() == Some(active.room_gen) {
                        saw_small_gen.set(None);
                        false
                    } else {
                        true
                    };
                    let vp = active.scroll.viewport(fw, fh);
                    let sel_bg = theme
                        .token_color("ui-selection-background", colors::UI_SELECTION_BACKGROUND);
                    let (inner, vis, unm) = with_transcript_selection(sel, sel_bg, || {
                        messages(&vc, &proj.state, vp, seed_cold, cx)
                    });
                    last_slice.set(Some((vis.start, vis.end, unm.start, unm.end)));
                    if selection_active(sel) {
                        sel.sync_state_window(&proj.state, vis, unm);
                    }
                    let column =
                        super::room_column(inner, window).pt(px(spacing::PORTAL_SPACE_COMPACT));
                    SelectionHost::new(
                        column,
                        sel.clone(),
                        theme,
                        Rc::new(make_action_callback(cx)),
                    )
                    .into_any_element()
                }
                Part::Typing => col()
                    .w_full()
                    .children(activity::typing_rows(&vc))
                    .into_any_element(),
            })
        });
        let rows = rows.ok().flatten();
        let host = div().relative().w_full().min_w_0().children(rows);
        if part == Part::Typing {
            return host;
        }
        // A picture or newly measured row changes total height: refresh the cached wrapper height
        // without forcing a full rebuild of history rows.
        let (height, ws_weak) = (Rc::clone(&self.height), self.ws.clone());
        let measure = canvas(
            move |bounds, _, cx| {
                let now = bounds.size.height;
                let was = height.replace(Some(now));
                if was.is_some_and(|was| (was - now).abs() > px(0.5)) {
                    let ws_weak = ws_weak.clone();
                    cx.defer(move |cx| {
                        _ = ws_weak.update(cx, |_, cx| cx.notify());
                    });
                }
            },
            |_, (), _, _| {},
        );
        host.child(measure.absolute().size_full())
    }
}

/// The messages: their last drawing, unless something they show or the visible window changed.
pub(super) fn show(vc: &ViewCtx<'_>, window: &Window, cx: &App) -> AnyElement {
    let view = &vc.active.history;
    let part = view.read(cx);
    let (fw, fh) = fallback_dims(Some(window));
    let sw = design(window.viewport_size().width).round() as i32;
    part.last_fallback.set((fw, fh, sw));
    let now = Drawn::of(vc, fw, fh, sw);
    let same = part.drawn.borrow().as_ref().is_some_and(|d| d.same(&now));
    let cached = same
        && !part.due.get()
        && !now.flags[5]
        && vc.active.pending_scroll.get().is_none()
        && !vc.active.metrics.has_pending_resize();
    part.drawn.replace(Some(now));
    match part.height.get().filter(|_| cached) {
        Some(height) => {
            let style = StyleRefinement::default().w_full().h(height).flex_none();
            view.clone().cached(style).into_any_element()
        }
        None => div().w_full().child(view.clone()).into_any_element(),
    }
}

fn event_row_kind(ev: &CanonicalRoomEvent) -> Option<PrevRow> {
    if ev.is_message() {
        Some(if ev.is_user_message() {
            PrevRow::User
        } else {
            PrevRow::Member
        })
    } else if matches!(
        ev.kind.as_str(),
        EVENT_TURN_DEFERRED
            | EVENT_ROOM_STOP_REQUESTED
            | EVENT_ROOM_DISBANDED
            | EVENT_ROOM_MEMBERS_CHANGED
    ) {
        Some(PrevRow::Notice)
    } else {
        None
    }
}

fn prev_row_before(events: &[CanonicalRoomEvent], idx: usize) -> PrevRow {
    events[..idx]
        .iter()
        .rev()
        .find_map(event_row_kind)
        .unwrap_or(PrevRow::None)
}

fn messages(
    vc: &ViewCtx<'_>,
    state: &TranscriptState,
    viewport: Viewport,
    seed_cold: bool,
    cx: &Context<Ws>,
) -> (Div, Range<usize>, Range<usize>) {
    let (active, theme) = (vc.active, vc.theme);
    let vis = active.chip_bounds.visibility();
    vis.set_scroll(active.scroll.handle().clone());
    vis.begin_frame();
    let mut body = col().w_full().min_w_0();
    let (mounted_vis, mounted_unm) = if active.loading && active.events.is_empty() {
        body = body.child(
            row()
                .justify_center()
                .py(px(24.0))
                .gap(px(8.0))
                .child(spinner(14.0, theme.text_tertiary()))
                .child(
                    div()
                        .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
                        .text_color(theme.text_tertiary())
                        .child(SharedString::new_static(
                            strings::BOTS_CANONICAL_LOADING_GROUP,
                        )),
                ),
        );
        (0..0, 0..0)
    } else if active.events.is_empty() && active.unsupported_notice.is_none() {
        body = body.child(
            div()
                .w_full()
                .py(px(24.0))
                .text_center()
                .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
                .text_color(theme.text_tertiary())
                .child(SharedString::new_static(
                    strings::BOTS_CANONICAL_COMPOSER_PLACEHOLDER,
                )),
        );
        (0..0, 0..0)
    } else {
        let out =
            render_windowed_rows(&active.metrics, state, viewport, *theme, seed_cold, |idx| {
                let ev = &active.events[idx];
                let prev = prev_row_before(&active.events, idx);
                let mut slot = col().w_full().min_w_0();
                if let Some(node) = render_event(idx, ev, vc, cx) {
                    let next = event_row_kind(ev).unwrap_or(PrevRow::Notice);
                    let gap = row_top_gap(prev, next);
                    slot = slot.child(node.when(gap > 0.0, |el| el.mt(px(gap))));
                }
                for line in activity::handoffs_after(ev.seq, vc) {
                    slot = slot.child(line);
                }
                slot
            });
        body = out.column.min_w_0();
        (out.visible, out.unmeasured)
    };
    vis.finish_frame();
    (body, mounted_vis, mounted_unm)
}
