//! Live-mode transcript auto-follow controller for [`WingsWorkspace`].
//! Keeps the transcript pinned to the bottom on session open, prompt submit,
//! and streaming growth while yielding at once when the user scrolls up. Fixture renders and
//! explicit `state_preset` captures are skipped so resting snapshots stay pixel-identical.
//! In GPUI `0.3.0` (`ScrollHandle`), `offset().y` is `0` at the top and
//! `-max_offset().y` at the bottom, and `scroll_to_bottom()` sets a flag
//! consumed during the enclosing scroll container's `prepaint` clamp pass
//! after Taffy computes the new frame's `content_size`.
use super::WingsWorkspace;
use gpui::{Context, Window};
use std::cell::Cell;
use std::rc::Rc;
use wings_transcript::model::MessageRole;
use wings_ui::scale::design;
#[path = "workspace_scroll_hold.rs"]
mod hold;
#[path = "older_messages.rs"]
pub(crate) mod older;
#[path = "workspace_scroll_page.rs"]
mod page;
#[path = "quote_jump_layout.rs"]
mod quote;
#[path = "workspace_scroll_restore.rs"]
mod restore;
pub(crate) use restore::Bookmark;
#[path = "timeline_glue.rs"]
pub(crate) mod timeline_glue;
#[path = "window_scroll_glue.rs"]
pub(crate) mod window_glue;
use hold::{ReaderHoldGates, active_session_key, content_signature, sync_gates};
pub(crate) use hold::{
    can_auto_scroll, observe_clarify, scroll_to_bottom, scroll_to_message_find_match,
    scroll_to_message_index,
};
pub(crate) use page::scroll_page_key;
#[cfg(test)]
use window_glue::record_dock;
pub(crate) use window_glue::{dock_foot, track_dock_foot};
/// Distance above the bottom within which downward scrolling re-pins auto-follow.
pub(crate) const REPIN_THRESHOLD_PX: f32 = ROUNDING_EPSILON_PX;
/// Layout-rounding guard so sub-pixel jitter is not treated as scroll or growth.
pub(crate) const ROUNDING_EPSILON_PX: f32 = 1.0;
/// A new prompt rejoins the tail only for a reader this close to it (`RUN_START_SNAP_THRESHOLD_PX`).
const PROMPT_SNAP_THRESHOLD_PX: f32 = 64.0;
/// Per-frame scroll geometry and transcript summary fed into [`TranscriptFollowState`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct ScrollSample<'a> {
    pub session_key: Option<&'a str>,
    pub content_sig: u64,
    pub message_count: usize,
    pub trailing_is_user: bool,
    pub offset_y: f32,
    pub max_y: f32,
}
/// Tracks whether the workspace transcript should stay pinned to the bottom.
#[derive(Clone, Debug)]
pub(crate) struct TranscriptFollowState {
    pinned: bool,
    gates: ReaderHoldGates,
    last_session_key: Option<String>,
    last_content_sig: u64,
    last_max_y: f32,
    last_offset_y: f32,
    dock_h: Rc<Cell<(f32, bool)>>,
    pending_bottom: bool,
    initialized: bool,
    last_message_count: usize,
    last_trailing_user: bool,
    defer_scheduled: bool,
    next_frame_scheduled: bool,
    pill_scrolled: bool,
    stage_pill_clear: Cell<bool>,
    arm_bottom: bool,
    quote: quote::QuoteState,
    reading: restore::ReadingPositions,
    pub(crate) window_metrics: window_glue::TabWindowMetrics,
    after_whole: Option<(Option<String>, older::AfterWhole)>,
}
impl Default for TranscriptFollowState {
    fn default() -> Self {
        Self {
            pinned: true,
            gates: ReaderHoldGates::default(),
            last_session_key: None,
            last_content_sig: 0,
            last_max_y: 0.0,
            last_offset_y: 0.0,
            dock_h: Rc::new(Cell::new((0.0, true))),
            pending_bottom: false,
            initialized: false,
            last_message_count: 0,
            last_trailing_user: false,
            defer_scheduled: false,
            next_frame_scheduled: false,
            pill_scrolled: false,
            stage_pill_clear: Cell::new(false),
            arm_bottom: false,
            quote: quote::QuoteState::default(),
            reading: restore::ReadingPositions::default(),
            window_metrics: window_glue::TabWindowMetrics::default(),
            after_whole: None,
        }
    }
}
impl TranscriptFollowState {
    /// Returns `true` while a `scroll_to_bottom()` request has not settled yet.
    pub(crate) fn is_pending_bottom(&self) -> bool {
        self.pending_bottom || self.arm_bottom
    }
    /// Updates cached stage-pill clearance and returns `true` only on `false -> true`.
    pub(crate) fn set_stage_pill_clear(&self, clear: bool) -> bool {
        !self.stage_pill_clear.replace(clear) && clear
    }
    /// Updates tracked stage-pill scrolled state and reports whether it flipped.
    pub(crate) fn sync_pill_scrolled(&mut self, y: f32, m: f32) -> bool {
        let now =
            self.is_pending_bottom() || super::stage_pill::stage_pill_offset_is_scrolled(y, m);
        let changed = now != self.pill_scrolled;
        self.pill_scrolled = now;
        changed
    }
    /// Returns `true` when new content and height growth should keep scrolling to bottom.
    #[cfg(test)]
    pub(crate) fn is_pinned(&self) -> bool {
        self.pinned
    }
    /// Returns the shared cell tracking `(composer-surface height, auto_follow_allowed)`.
    pub(crate) fn dock_height_cell(&self) -> Rc<Cell<(f32, bool)>> {
        Rc::clone(&self.dock_h)
    }
    fn sync_pin(&self) {
        self.dock_h
            .set((self.dock_h.get().0, self.can_auto_follow()));
    }
    /// Re-pins auto-follow to the bottom and marks a bottom scroll pending.
    pub(crate) fn pin_to_bottom(&mut self, offset_y: f32, max_y: f32) {
        let (max_y, offset_y, _) = geometry(offset_y, max_y);
        (self.last_offset_y, self.last_max_y) = (offset_y, max_y);
        (self.pinned, self.pending_bottom, self.arm_bottom) = (true, true, true);
        self.reading.cancel_restore();
        self.sync_pin();
    }
    fn reset_empty(&mut self, session_key: Option<&str>, content_sig: u64) {
        if self.last_session_key.as_deref() != session_key {
            self.gates.hold.set(false);
        }
        self.last_session_key = session_key.map(str::to_owned);
        (self.last_content_sig, self.last_message_count) = (content_sig, 0);
        (self.last_max_y, self.last_offset_y, self.arm_bottom) = (0.0, 0.0, false);
        (self.last_trailing_user, self.pinned, self.pending_bottom) = (false, true, false);
        self.stage_pill_clear.set(false);
        self.initialized = true;
        self.sync_pin();
    }
    fn scroll_motion(&self, offset_y: f32, max_y: f32, distance: f32) -> (bool, bool) {
        let eps = ROUNDING_EPSILON_PX;
        let prev_dist = (self.last_max_y + self.last_offset_y).max(0.0);
        let grew = max_y > self.last_max_y + eps;
        let not_shrink = max_y >= self.last_max_y - 0.5 || distance > prev_dist + eps;
        let up = distance > eps && offset_y > self.last_offset_y + eps && not_shrink;
        (grew, up)
    }
    fn raw_moved_down(&self, raw_offset_y: f32, raw_max_y: f32) -> bool {
        raw_max_y.is_finite()
            && raw_max_y >= 0.0
            && raw_offset_y.is_finite()
            && raw_offset_y < self.last_offset_y
    }
    fn record_geometry(&mut self, offset_y: f32, max_y: f32) {
        if !self.can_auto_follow()
            || (offset_y - self.last_offset_y).abs() > ROUNDING_EPSILON_PX
            || offset_y <= -max_y
        {
            self.last_offset_y = offset_y;
        } else if max_y < self.last_max_y {
            self.last_offset_y = self.last_offset_y.max(-max_y);
        }
        self.last_max_y = max_y;
    }
    /// Evaluates one render-time snapshot and returns `true` when the caller
    /// should arm `ScrollHandle::scroll_to_bottom()`.
    pub(crate) fn step(&mut self, s: ScrollSample<'_>) -> bool {
        let (max_y, offset_y, distance) = geometry(s.offset_y, s.max_y);
        let (sig, n, u) = (s.content_sig, s.message_count, s.trailing_is_user);
        let session_changed = self.last_session_key.as_deref() != s.session_key;
        let content_changed = !self.initialized || self.last_content_sig != sig;
        let new_trailing_user =
            content_changed && u && (!self.last_trailing_user || n > self.last_message_count);
        let first_rows = session_changed || self.last_message_count == 0;
        if first_rows && n > 0 && self.begin_restore(&s) {
            return false;
        }
        if session_changed || !self.initialized {
            self.last_session_key = s.session_key.map(str::to_owned);
            self.last_content_sig = sig;
            (self.last_message_count, self.last_trailing_user) = (n, u);
            (self.last_max_y, self.last_offset_y, self.initialized) = (max_y, offset_y, true);
            self.arm_bottom = false;
            if session_changed {
                self.gates.hold.set(false);
                self.pinned = true;
            }
            self.pending_bottom = self.can_auto_follow() && n > 0;
            self.sync_pin();
            return self.pending_bottom;
        }
        let (grew, up) = self.scroll_motion(offset_y, max_y, distance);
        let at_bottom = distance <= REPIN_THRESHOLD_PX;
        let repin = at_bottom && self.raw_moved_down(s.offset_y, s.max_y);
        let mut should_scroll = false;
        if !self.gates.historical {
            if self.pending_bottom {
                if at_bottom || up {
                    (self.pending_bottom, self.pinned) = (false, at_bottom);
                    self.arm_bottom &= !up;
                } else if self.pinned && grew {
                    should_scroll = true;
                }
            } else if up {
                (self.pinned, self.arm_bottom) = (false, false);
            } else if self.pinned {
                should_scroll |= grew;
            } else if repin {
                self.pinned = true;
            }
            if repin && !self.gates.text_selection {
                self.gates.hold.set(false);
            }
        }
        if new_trailing_user {
            let near = self.pinned || distance < PROMPT_SNAP_THRESHOLD_PX;
            if near && !self.gates.blocks_auto_scroll() && !self.reading.is_restoring() {
                (self.pinned, should_scroll) = (true, n > 0);
            }
        } else if content_changed && self.pinned && n > 0 {
            should_scroll = true;
        }
        if self.gates.blocks_auto_scroll() {
            (self.pending_bottom, should_scroll, self.arm_bottom) = (false, false, false);
        }
        self.last_content_sig = sig;
        (self.last_message_count, self.last_trailing_user) = (n, u);
        self.record_geometry(offset_y, max_y);
        self.pending_bottom |= should_scroll;
        self.sync_pin();
        should_scroll
    }
    /// Reconciles tracked scroll geometry after GPUI finishes `prepaint`.
    ///
    /// Returns `true` when content grew while pinned (leaving the viewport
    /// above the new bottom) so the caller should re-arm `scroll_to_bottom()`
    /// and request a redraw.
    pub(crate) fn reconcile_post_layout(&mut self, raw_offset_y: f32, raw_max_y: f32) -> bool {
        let (max_y, offset_y, distance) = geometry(raw_offset_y, raw_max_y);
        let (grew, up) = self.scroll_motion(offset_y, max_y, distance);
        let moved_down = self.raw_moved_down(raw_offset_y, raw_max_y);
        let at_bottom = distance <= REPIN_THRESHOLD_PX;
        let was_following = self.pinned || self.pending_bottom;
        let mut should_scroll = false;
        if !self.gates.historical {
            if up {
                (self.pending_bottom, self.pinned, self.arm_bottom) = (false, false, false);
            } else if at_bottom {
                if moved_down && !self.gates.text_selection {
                    self.gates.hold.set(false);
                }
                self.pending_bottom = false;
                self.pinned = was_following || moved_down;
            } else if self.pinned && grew {
                (self.pending_bottom, should_scroll) = (true, true);
            } else {
                self.pending_bottom = self.arm_bottom;
            }
        }
        if self.gates.blocks_auto_scroll() {
            (self.pending_bottom, should_scroll, self.arm_bottom) = (false, false, false);
        }
        self.arm_bottom |= should_scroll;
        self.record_geometry(offset_y, max_y);
        self.sync_pin();
        should_scroll
    }
}
fn geometry(y: f32, m: f32) -> (f32, f32, f32) {
    if !m.is_finite() || m <= 0.0 {
        return (0.0, 0.0, 0.0);
    }
    let offset_y = if y.is_finite() { y.clamp(-m, 0.0) } else { -m };
    (m, offset_y, (m + offset_y).max(0.0))
}
/// Returns vertical pixels remaining below the scroll viewport bottom.
#[cfg(test)]
pub(crate) fn distance_from_bottom(offset_y: f32, max_y: f32) -> f32 {
    geometry(offset_y, max_y).2
}
fn run_post_layout_check(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    if !can_auto_scroll(ws) || ws.workspace.transcript.messages.is_empty() {
        return;
    }
    sync_gates(ws, cx);
    let quote_moved = quote::after_layout(ws, cx);
    timeline_glue::navigation::wanted::settle(ws, cx);
    let offset_y = design(ws.transcript_scroll.offset().y);
    let max_y = design(ws.transcript_scroll.max_offset().y);
    let held = ws.transcript_follow.reading.take_held();
    if held != 0.0 {
        ws.transcript_follow.shift_down(held);
    }
    let mut dirty = ws.transcript_follow.reconcile_post_layout(offset_y, max_y);
    let restored = restore::after_layout(ws);
    dirty |= restored;
    if dirty {
        ws.transcript_pill.hide();
    }
    let scrolled_up =
        !ws.transcript_follow.is_following_bottom() || ws.transcript_pill.is_visible();
    if ws.workspace.composer.scrolled_up != scrolled_up {
        ws.workspace.composer.scrolled_up = scrolled_up;
        dirty = true;
    }
    dirty |= ws.transcript_follow.sync_pill_scrolled(offset_y, max_y);
    dirty |= window_glue::needs_refresh(ws, offset_y, max_y);
    // A restore has already moved the handle, but the measured tops still
    // belong to the frame before it moved. Resolve quotes on the redraw.
    if !restored
        || !matches!(
            ws.transcript_follow.after_whole,
            Some((_, older::AfterWhole::JumpToReply(..)))
        )
    {
        older::after_layout(ws, cx);
    }
    if restored {
        cx.notify();
    } else if dirty || quote_moved {
        super::cached_panes::redraw_chat(ws, cx);
    }
    crate::live_client::media_fetch::viewport::on_post_layout(ws, offset_y, max_y, cx);
}
/// Synchronizes [`WingsWorkspace::transcript_scroll`] during `Render::render`.
pub(crate) fn sync(ws: &mut WingsWorkspace, window: &mut Window, cx: &mut Context<WingsWorkspace>) {
    #[cfg(test)]
    crate::redraw_guard::count(ws);
    timeline_glue::sync_for_render(ws, cx);
    timeline_glue::navigation::sync(ws, window, cx);
    window_glue::sync_for_render(ws, cx);
    older::before_layout(ws);
    let session_key = active_session_key(ws);
    let live = ws.is_live_mode() && ws.options.state_preset.is_none();
    let visible = ws.shell.active_nav.is_native() && !ws.show_connect();
    if !visible {
        ws.transcript_pill.hide();
        if live {
            ws.workspace.composer.scrolled_up = false;
        }
    } else {
        ws.transcript_pill.sync_session(session_key.as_deref());
        ws.transcript_pill
            .set_historical(timeline_glue::navigation::historical(ws));
    }
    if !can_auto_scroll(ws) {
        ws.transcript_follow.quote.cancel();
        let non_empty = !ws.workspace.transcript.messages.is_empty();
        if visible && non_empty && std::mem::take(&mut ws.transcript_follow.arm_bottom) {
            ws.transcript_scroll.scroll_to_bottom();
            window_glue::mark_follow_tail(ws);
        }
        return;
    }
    sync_gates(ws, cx);
    quote::before_layout(ws, cx);
    let content_sig = content_signature(&ws.workspace.transcript);
    let message_count = ws.workspace.transcript.messages.len();
    if message_count == 0 {
        ws.transcript_follow
            .reset_empty(session_key.as_deref(), content_sig);
        ws.transcript_pill.hide();
        ws.workspace.composer.scrolled_up = false;
        return;
    }
    let trailing_is_user = ws
        .workspace
        .transcript
        .messages
        .last()
        .is_some_and(|msg| msg.role == MessageRole::User);
    let sample = ScrollSample {
        session_key: session_key.as_deref(),
        content_sig,
        message_count,
        trailing_is_user,
        offset_y: design(ws.transcript_scroll.offset().y),
        max_y: window_glue::max_offset_y(ws),
    };
    let should_scroll = ws.transcript_follow.step(sample);
    restore::before_layout(ws);
    if std::mem::take(&mut ws.transcript_follow.arm_bottom) || should_scroll {
        ws.transcript_scroll.scroll_to_bottom();
        ws.transcript_pill.hide();
    } else if ws.transcript_follow.is_following_bottom()
        && geometry(sample.offset_y, sample.max_y).2 <= REPIN_THRESHOLD_PX
    {
        ws.transcript_pill.hide();
    }
    ws.workspace.composer.scrolled_up =
        !ws.transcript_follow.is_following_bottom() || ws.transcript_pill.is_visible();
    if !ws.transcript_follow.defer_scheduled {
        ws.transcript_follow.defer_scheduled = true;
        cx.defer_in(window, |ws, _window, cx| {
            ws.transcript_follow.defer_scheduled = false;
            run_post_layout_check(ws, cx);
        });
    }
    if should_scroll && !ws.transcript_follow.next_frame_scheduled {
        ws.transcript_follow.next_frame_scheduled = true;
        let weak = cx.weak_entity();
        window.on_next_frame(move |_window, cx| {
            let _ = weak.update(cx, |ws, cx| {
                ws.transcript_follow.next_frame_scheduled = false;
                run_post_layout_check(ws, cx);
            });
        });
    }
    ws.transcript_follow
        .sync_pill_scrolled(sample.offset_y, sample.max_y);
}
#[cfg(test)]
mod tests {
    use gpui::{Pixels, VisualTestContext, point, px, size};
    use wings_transcript::model::{
        ApprovalCardModel, ClarifyCardModel, MessageRole, ToolCallItem, TranscriptMessage,
        TranscriptState,
    };

    use super::{ScrollSample, TranscriptFollowState, content_signature};
    use crate::fixture_loader::LoadedWorkspace;
    use crate::globals::register_globals;
    use crate::workspace::{ConnectionMode, WingsWorkspace};
    use crate::{RuntimeOptions, install_test_guards};
    pub(super) fn sample<'a>(
        session_key: Option<&'a str>,
        content_sig: u64,
        message_count: usize,
        trailing_is_user: bool,
        offset_y: f32,
        max_y: f32,
    ) -> ScrollSample<'a> {
        ScrollSample {
            session_key,
            content_sig,
            message_count,
            trailing_is_user,
            offset_y,
            max_y,
        }
    }
    pub(super) fn settled_state(session: &str, sig: u64, max_y: f32) -> TranscriptFollowState {
        let mut state = TranscriptFollowState::default();
        assert!(state.is_pinned());
        assert!(state.step(sample(Some(session), sig, 2, false, -max_y, max_y)));
        assert!(!state.reconcile_post_layout(-max_y, max_y));
        assert!(state.is_pinned());
        state
    }
    pub(super) fn step_s1(
        s: &mut TranscriptFollowState,
        sig: u64,
        n: usize,
        u: bool,
        y: f32,
        m: f32,
    ) -> bool {
        s.step(sample(Some("default:s1"), sig, n, u, y, m))
    }
    #[test]
    fn initial_state_is_pinned_and_scrolls_on_session_open() {
        let mut s = TranscriptFollowState::default();
        assert!(s.is_pinned() && step_s1(&mut s, 10, 4, false, 0.0, 500.0) && s.is_pinned());
        assert!(!s.reconcile_post_layout(-500.0, 500.0) && s.is_pinned());
    }
    #[test]
    fn streaming_height_growth_stays_pinned_and_requests_scroll() {
        let mut s = settled_state("default:s1", 10, 500.0);
        assert!(step_s1(&mut s, 10, 2, false, -500.0, 900.0) && s.is_pinned());
        assert!(!s.reconcile_post_layout(-900.0, 900.0) && s.is_pinned());
        assert!(step_s1(&mut s, 11, 2, false, -900.0, 900.0) && s.is_pinned());
    }
    #[test]
    fn user_scroll_up_unpins_without_yanking_back() {
        let mut s = settled_state("default:s1", 10, 900.0);
        assert!(!step_s1(&mut s, 10, 2, false, -700.0, 900.0) && !s.is_pinned());
        assert!(!step_s1(&mut s, 11, 2, false, -700.0, 1200.0) && !s.is_pinned());
        assert!(!s.reconcile_post_layout(-700.0, 1200.0) && !s.is_pinned());
    }
    #[test]
    fn user_scroll_up_within_rounding_epsilon_stays_pinned() {
        let mut s = settled_state("default:s1", 10, 900.0);
        assert!(!step_s1(&mut s, 10, 2, false, -899.2, 900.0) && s.is_pinned());
        assert!(!step_s1(&mut s, 10, 2, false, -899.0, 900.0) && s.is_pinned());
    }
    #[test]
    fn session_switch_resets_pinned_and_requests_scroll() {
        let mut s = settled_state("default:s1", 10, 900.0);
        assert!(!step_s1(&mut s, 10, 2, false, -500.0, 900.0) && !s.is_pinned());
        assert!(s.step(sample(Some("default:s2"), 20, 5, false, -500.0, 900.0)) && s.is_pinned());
        assert!(!s.step(sample(Some("default:s3"), 30, 0, false, 0.0, 0.0)) && s.is_pinned());
        assert!(s.step(sample(Some("default:s3"), 31, 3, false, 0.0, 0.0)) && s.is_pinned());
    }
    #[test]
    fn new_trailing_user_message_repins_and_requests_scroll() {
        let mut s = settled_state("default:s1", 10, 900.0);
        assert!(!step_s1(&mut s, 10, 2, false, -400.0, 900.0) && !s.is_pinned());
        // Someone reading 500 px up is not pulled down, whoever sent the prompt.
        assert!(!step_s1(&mut s, 11, 3, true, -400.0, 900.0) && !s.is_pinned());
        assert!(!step_s1(&mut s, 11, 3, false, -850.0, 900.0) && !s.is_pinned());
        assert!(step_s1(&mut s, 12, 4, true, -850.0, 900.0) && s.is_pinned());
        assert!(!s.reconcile_post_layout(-1050.0, 1050.0));
        assert!(!step_s1(&mut s, 11, 3, true, -500.0, 1050.0) && !s.is_pinned());
        assert!(!step_s1(&mut s, 12, 3, true, -500.0, 1050.0) && !s.is_pinned());
        assert!(!step_s1(&mut s, 13, 4, true, -500.0, 1050.0) && !s.is_pinned());
    }
    #[test]
    fn post_layout_reconcile_chases_growth_and_repins_after_manual_scroll_to_bottom() {
        let mut s = settled_state("default:s1", 10, 500.0);
        assert!(s.reconcile_post_layout(-500.0, 850.0) && s.is_pinned());
        assert!(!step_s1(&mut s, 10, 2, false, -500.0, 850.0) && s.is_pinned());
        assert!(!s.reconcile_post_layout(-850.0, 850.0));
        assert!(!step_s1(&mut s, 10, 2, false, -200.0, 850.0) && !s.is_pinned());
        assert!(!s.reconcile_post_layout(-850.0, 850.0) && s.is_pinned());
    }
    #[test]
    fn content_signature_tracks_transcript_fields() {
        let mut tr = TranscriptState::default();
        let mut prev = content_signature(&tr);
        assert_eq!(prev, content_signature(&tr));
        let muts: [fn(&mut TranscriptState); 9] = [
            |t| t.messages.push(TranscriptMessage::default()),
            |t| t.messages[0].id = "m2".into(),
            |t| t.messages[0].content.push_str("hi there"),
            |t| t.messages[0].tool_calls.push(ToolCallItem::default()),
            |t| t.messages[0].reasoning_summary = Some("thinking".into()),
            |t| t.messages[0].streaming = true,
            |t| t.busy = true,
            |t| t.messages[0].approval = Some(ApprovalCardModel::default()),
            |t| t.messages[0].clarify = Some(ClarifyCardModel::default()),
        ];
        for f in muts {
            f(&mut tr);
            let next = content_signature(&tr);
            assert_ne!(prev, next);
            prev = next;
        }
    }
    pub(super) fn long_transcript_workspace(session_id: &str, count: usize) -> LoadedWorkspace {
        let mut ws = LoadedWorkspace::empty(None);
        (ws.active_profile, ws.active_session_id) = ("default".into(), Some(session_id.into()));
        for idx in 0..count {
            let mut m = TranscriptMessage::default();
            let role = [MessageRole::User, MessageRole::Assistant][idx % 2];
            (m.id, m.role, m.content) = (
                format!("m-{idx}"),
                role,
                format!(
                    "Turn {idx}: repeated paragraph text to force vertical overflow across the \
                     transcript viewport so scroll clamping and auto-follow are exercised.\n\n\
                     Line two for turn {idx} adds extra vertical height."
                ),
            );
            ws.transcript.messages.push(m);
        }
        ws
    }
    pub(super) type WsWin = gpui::WindowHandle<WingsWorkspace>;
    pub(super) fn draw_frame(vcx: &mut VisualTestContext) {
        vcx.update(|w, app| {
            w.refresh();
            w.draw(app).clear(app);
        });
        vcx.run_until_parked();
    }
    pub(super) fn open_ws(
        ws: LoadedWorkspace,
        mode: ConnectionMode,
        (w, h): (f32, f32),
        cx: &mut gpui::TestAppContext,
    ) -> (WsWin, VisualTestContext) {
        let opts = RuntimeOptions::default();
        cx.update(|cx| register_globals(cx, opts.clone(), None));
        let win = cx.open_window(size(px(w), px(h)), |_, cx| {
            WingsWorkspace::from_loaded(ws, mode, opts, cx)
        });
        (win, VisualTestContext::from_window(win.into(), cx))
    }
    pub(super) fn edit(w: &WsWin, v: &mut VisualTestContext, f: impl FnOnce(&mut WingsWorkspace)) {
        w.update(v, |ws, _, cx| {
            f(ws);
            cx.notify();
        })
        .unwrap();
        draw_frame(v);
    }
    pub(super) fn scroll_pos(w: &WsWin, v: &VisualTestContext) -> (Pixels, Pixels) {
        w.read_with(v, |ws, _| {
            (
                ws.transcript_scroll.max_offset().y,
                ws.transcript_scroll.offset().y,
            )
        })
        .unwrap()
    }
    pub(super) fn push_msg(
        w: &WsWin,
        v: &mut VisualTestContext,
        id: &str,
        role: MessageRole,
        text: &str,
    ) {
        edit(w, v, |ws| {
            let mut m = TranscriptMessage::default();
            (m.id, m.role, m.content) = (id.into(), role, text.into());
            m.streaming = role == MessageRole::Assistant;
            ws.workspace.transcript.messages.push(m);
        });
    }
    fn set_dist(w: &WsWin, v: &mut VisualTestContext, d: f32) {
        edit(w, v, |ws| {
            let y = -ws.transcript_scroll.max_offset().y + px(d);
            ws.transcript_scroll.set_offset(point(px(0.0), y));
        });
    }

    #[gpui::test]
    fn live_workspace_auto_scrolls_and_fixture_mode_stays_at_top(cx: &mut gpui::TestAppContext) {
        install_test_guards();
        let su = |w: &WsWin, v: &VisualTestContext| {
            w.read_with(v, |ws, _| ws.workspace.composer.scrolled_up)
                .unwrap()
        };
        let mut fix = long_transcript_workspace("fix-1", 18);
        fix.composer.scrolled_up = true;
        let (fw, mut fv) = open_ws(fix, ConnectionMode::Fixture, (1200.0, 600.0), cx);
        draw_frame(&mut fv);
        let (fm, fo) = scroll_pos(&fw, &fv);
        assert!(fm > px(0.0) && fo == px(0.0) && su(&fw, &fv), "fixture");
        let live_ws = long_transcript_workspace("live-1", 18);
        let (w, mut v) = open_ws(live_ws, ConnectionMode::Connected, (1200.0, 600.0), cx);
        draw_frame(&mut v);
        let (m1, o1) = scroll_pos(&w, &v);
        assert!(m1 > px(100.0) && o1 == -m1 && !su(&w, &v), "live open");
        let s1 = "Streaming reply\n\nSecond paragraph\n\nThird paragraph";
        push_msg(&w, &mut v, "m-18", MessageRole::Assistant, s1);
        let (m2, o2) = scroll_pos(&w, &v);
        assert!(m2 > m1 && o2 == -m2 && !su(&w, &v), "streaming delta");
        let top = point(px(0.0), px(0.0));
        edit(&w, &mut v, |ws| ws.transcript_scroll.set_offset(top));
        edit(&w, &mut v, |ws| {
            let last = ws.workspace.transcript.messages.last_mut().unwrap();
            last.content
                .push_str("\n\nFourth paragraph\n\nFifth paragraph");
        });
        let (m3, o3) = scroll_pos(&w, &v);
        assert!(m3 > m2 && o3 == px(0.0) && su(&w, &v), "no yank");
        set_dist(&w, &mut v, 40.0);
        push_msg(&w, &mut v, "m-19", MessageRole::User, "Follow-up prompt");
        let (m4, o4) = scroll_pos(&w, &v);
        assert!(m4 > m3 && o4 == -m4 && !su(&w, &v), "user re-pins");
        edit(&w, &mut v, |ws| ws.transcript_scroll.set_offset(top));
        let pinned = |vc: &VisualTestContext| {
            w.read_with(vc, |ws, _| ws.transcript_follow.is_pinned())
                .unwrap()
        };
        assert!(!pinned(&v) && su(&w, &v));
        w.update(&mut v, |ws, win, cx| {
            let act = wings_transcript::model::TranscriptAction::ScrollToBottom;
            ws.handle_transcript_action_in(act, win, cx);
        })
        .unwrap();
        draw_frame(&mut v);
        let (mm, om) = scroll_pos(&w, &v);
        assert!(om == -mm && pinned(&v) && !su(&w, &v));
        let s2 = "Post-repin streaming reply\n\nSecond paragraph";
        push_msg(&w, &mut v, "m-20", MessageRole::Assistant, s2);
        let (m5, o5) = scroll_pos(&w, &v);
        assert!(m5 > m4 && o5 == -m5, "post-repin stays pinned");

        let notifies = std::rc::Rc::new(std::cell::Cell::new(0usize));
        let nref = std::rc::Rc::clone(&notifies);
        let entity = w.entity(&v).expect("entity");
        let _sub = v.update(|_, app| app.observe(&entity, move |_, _| nref.set(nref.get() + 1)));
        draw_frame(&mut v);
        draw_frame(&mut v);
        assert_eq!(notifies.get(), 0, "idle render must not loop");
    }

    #[gpui::test]
    fn scroll_pill_measures_dock_bucketing_hysteresis_and_session_reset(
        cx: &mut gpui::TestAppContext,
    ) {
        install_test_guards();
        let mut ws = long_transcript_workspace("s1", 36);
        let (c, br) = (&mut ws.composer, Some("fix/sample-branch".into()));
        (c.background_task_count, c.show_status_grip) = (1, true);
        (c.branch_label, c.workspace_label) = (br, Some("home".into()));
        let (w, mut v) = open_ws(ws, ConnectionMode::Fixture, (1440.0, 900.0), cx);
        let ps = w.read_with(&v, |ws, _| ws.transcript_pill.clone()).unwrap();
        let pb = |v: &mut VisualTestContext| v.debug_bounds("transcript-scroll-bottom").unwrap();
        draw_frame(&mut v);
        draw_frame(&mut v);
        let (m0, i0, f0) = (
            scroll_pos(&w, &v).0,
            ps.bottom_inset_px(),
            ps.fold_extension_px(),
        );
        let y0 = pb(&mut v).origin.y;
        assert!(m0 > px(200.0) && ps.is_visible());
        edit(&w, &mut v, |s| s.workspace.composer.branch_label = None);
        draw_frame(&mut v);
        let (b1, dm) = (pb(&mut v), scroll_pos(&w, &v).0 - m0);
        assert_eq!((i0, ps.bottom_inset_px(), dm), (-3.0, 2.0, px(-25.0)));
        assert_eq!((f0, ps.fold_extension_px()), (81.0, 52.0));
        assert!(y0 == px(693.0) && b1.origin.y == px(717.0) && b1.size.height == px(32.0));
        let dists = [0.0, 30.0, 48.0, 49.0, 30.0, 17.0, 16.0, 60.0];
        let wants = [false, false, false, true, true, true, false, true];
        for (d, want) in dists.into_iter().zip(wants) {
            set_dist(&w, &mut v, d);
            assert_eq!(ps.is_visible(), want, "distance={d}");
        }
        let set_dock = |v: &mut VisualTestContext, bg, grip| {
            edit(&w, v, |s| {
                (
                    s.workspace.composer.background_task_count,
                    s.workspace.composer.show_status_grip,
                ) = (bg, grip);
            });
            draw_frame(v);
        };
        set_dock(&mut v, 0, true);
        assert_eq!((ps.bottom_inset_px(), ps.fold_extension_px()), (-4.0, 58.0));
        set_dock(&mut v, 0, false);
        assert_eq!((ps.bottom_inset_px(), ps.fold_extension_px()), (-4.0, 58.0));
        set_dist(&w, &mut v, 90.0);
        let w_below_fold = pb(&mut v).size.width;
        set_dist(&w, &mut v, 100.0);
        assert!(w_below_fold > pb(&mut v).size.width);
        set_dock(&mut v, 1, true);
        edit(&w, &mut v, |ws| {
            ws.workspace.active_session_id = Some("s2".into());
            let y = -ws.transcript_scroll.max_offset().y + px(30.0);
            ws.transcript_scroll.set_offset(point(px(0.0), y));
        });
        assert!(!ps.is_visible());
        edit(&w, &mut v, |s| {
            s.workspace.composer.branch_label = Some("b".into())
        });
        set_dist(&w, &mut v, 0.0);
        edit(&w, &mut v, |s| s.workspace.composer.branch_label = None);
        draw_frame(&mut v);
        assert_eq!(scroll_pos(&w, &v).1, -scroll_pos(&w, &v).0);
        drop(v);
        let dir = env!("CARGO_MANIFEST_DIR");
        let path = format!("{dir}/../../fixtures/golden-state.json");
        let mut run = |id: &str, (pw, ph)| {
            let ws = LoadedWorkspace::load_from_path(path.as_ref()).unwrap();
            let mut opts = RuntimeOptions {
                fixture_mode: true,
                ..Default::default()
            };
            opts.state_preset = Some(id.into());
            cx.update(|cx| register_globals(cx, opts.clone(), None));
            let win = cx.open_window(size(px(pw), px(ph)), |_, cx| {
                WingsWorkspace::from_loaded(ws, ConnectionMode::Fixture, opts, cx)
            });
            cx.simulate_window_scale_factor_change(win.into(), 1.0);
            let mut v = VisualTestContext::from_window(win.into(), cx);
            (0..3).for_each(|_| draw_frame(&mut v));
            let ps = win.read_with(&v, |s, _| s.transcript_pill.clone()).unwrap();
            let pb = v.debug_bounds("transcript-scroll-bottom").unwrap();
            let cb = v.debug_bounds("portal-composer").unwrap();
            (ps, pb, cb)
        };
        let (pl, bl, cl) = run("transcript-scroll-bottom-pill", (1440.0, 900.0));
        assert!(pl.is_visible() && (pl.bottom_inset_px(), pl.fold_extension_px()) == (-4.0, 58.0));
        assert!(bl.origin.y == px(749.0) && cl.size.height == px(54.0));
        let (pn, bn, cn) = run("narrow-width-chat", (1200.0, 800.0));
        assert!(pn.is_visible() && (pn.bottom_inset_px(), pn.fold_extension_px()) == (0.0, 126.0));
        assert!(bn.origin == point(px(621.0), px(569.0)) && bn.size == size(px(111.0), px(32.0)));
        assert_eq!(cn.size.height, px(130.0));
    }
}
#[cfg(test)]
#[path = "composer_glue.rs"]
mod composer_wrap_tests;
#[cfg(test)]
#[path = "workspace_scroll_tests.rs"]
mod review_scroll_tests;
#[cfg(test)]
#[path = "text_prefs_tests.rs"]
mod text_prefs_tests;
