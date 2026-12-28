//! Reader-hold gating helpers for [`super::TranscriptFollowState`].
//!
//! Mirrors Hermes Desktop's `useReaderHold` contract (`thread/use-reader-hold.ts`):
//! stick-to-bottom auto-scroll is gated synchronously on:
//! - viewing a non-live historical transcript page (`historical`),
//! - an explicit reader hold (`hold.active`), and
//! - a non-collapsed text selection inside the transcript (`text_selection`).

use super::{TranscriptFollowState, geometry};
use crate::globals::ProtocolClientGlobal;
use crate::workspace::WingsWorkspace;
use gpui::{App, Context, Entity, Subscription, point};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use wings_composer::ComposerInput;
use wings_transcript::find::{
    FindMatch, has_mounted_message_blocks, intra_row_scroll_offset, measured_message_height_px,
    message_searchable_len_in, resolve_match_intra_offset_px,
};
use wings_transcript::model::TranscriptState;
use wings_ui::scale::{design, px};

#[path = "selection_lineage.rs"]
mod selection_lineage;

/// Synchronous explicit reader-hold flag mirroring Hermes Desktop's `ReaderHold`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ReaderHold {
    pub(crate) active: bool,
}

impl ReaderHold {
    /// Updates the hold flag, returning `true` only when its value changed.
    pub(crate) fn set(&mut self, value: bool) -> bool {
        if self.active == value {
            return false;
        }
        self.active = value;
        true
    }
}

/// Combined gating flags consulted by [`TranscriptFollowState`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ReaderHoldGates {
    pub(crate) historical: bool,
    pub(crate) hold: ReaderHold,
    pub(crate) text_selection: bool,
}

impl ReaderHoldGates {
    /// Returns `true` when any gate suppresses stick-to-bottom auto-scroll.
    pub(crate) const fn blocks_auto_scroll(self) -> bool {
        self.historical || self.hold.active || self.text_selection
    }
}

impl TranscriptFollowState {
    fn sync_gate_change(&mut self, changed: bool) -> bool {
        if self.gates.blocks_auto_scroll() {
            (self.pending_bottom, self.arm_bottom) = (false, false);
        }
        if changed {
            self.sync_pin();
        }
        changed
    }

    /// Sets or clears the explicit reader hold, returning `true` if it changed.
    pub(crate) fn set_reader_hold(&mut self, active: bool) -> bool {
        let changed = self.gates.hold.set(active);
        self.sync_gate_change(changed)
    }

    /// Returns `true` when the explicit reader hold is active.
    pub(crate) fn is_reader_hold_active(&self) -> bool {
        self.gates.hold.active
    }

    /// Updates whether the active tab is showing a historical transcript window.
    pub(crate) fn set_historical(&mut self, historical: bool) -> bool {
        let changed = self.gates.historical != historical;
        self.gates.historical = historical;
        self.sync_gate_change(changed)
    }

    /// Returns `true` when the active tab is showing a historical transcript window.
    pub(crate) fn is_historical(&self) -> bool {
        self.gates.historical
    }

    /// Updates whether the transcript holds a non-collapsed text selection.
    pub(crate) fn set_text_selection(&mut self, active: bool) -> bool {
        let changed = self.gates.text_selection != active;
        self.gates.text_selection = active;
        self.sync_gate_change(changed)
    }

    /// Returns `true` when the transcript holds a non-collapsed text selection.
    #[cfg(test)]
    pub(crate) fn has_text_selection(&self) -> bool {
        self.gates.text_selection
    }

    /// Returns `true` when pinned at the bottom without an active explicit reader hold.
    pub(crate) fn is_at_bottom(&self) -> bool {
        self.pinned && !self.gates.hold.active
    }

    /// Returns `true` when actively following the live tail (`is_at_bottom && !historical`).
    pub(crate) fn is_following_bottom(&self) -> bool {
        self.is_at_bottom() && !self.gates.historical
    }

    /// Returns `true` when automatic stick-to-bottom scrolling is permitted.
    pub(crate) fn can_auto_follow(&self) -> bool {
        self.is_following_bottom() && !self.gates.text_selection
    }

    /// Re-pins and arms a bottom scroll unless a reader-hold gate blocks it.
    pub(crate) fn scroll_to_bottom_unless_selecting(&mut self, offset_y: f32, max_y: f32) -> bool {
        if self.gates.blocks_auto_scroll() {
            return false;
        }
        self.pin_to_bottom(offset_y, max_y);
        true
    }
}

impl WingsWorkspace {
    /// Sets or clears the explicit transcript reader hold, returning `true` if it changed.
    pub fn set_reader_hold(&mut self, active: bool) -> bool {
        let changed = self.transcript_follow.set_reader_hold(active);
        if changed && can_auto_scroll(self) {
            self.workspace.composer.scrolled_up =
                !self.transcript_follow.is_following_bottom() || self.transcript_pill.is_visible();
        }
        changed
    }

    /// Returns `true` when the explicit transcript reader hold is active.
    pub fn reader_hold_active(&self) -> bool {
        self.transcript_follow.is_reader_hold_active()
    }
}

/// Computes a fast, deterministic signature for the transcript's bottom-edge state.
pub(crate) fn content_signature(tr: &TranscriptState) -> u64 {
    let mut h = DefaultHasher::new();
    (
        tr.messages.len(),
        tr.busy,
        tr.error_banner.as_ref().map(String::len),
        &tr.provider_wait,
        tr.attachment_images.len(),
    )
        .hash(&mut h);
    (
        &tr.wait.model_display,
        tr.wait.elapsed_s,
        tr.wait.thinking_elapsed_s,
        tr.wait.kind,
        tr.wait.compacting,
        &tr.wait.drafting_verb,
        &tr.wait.provider_wait,
        (tr.wait.settling, tr.wait.stalled, tr.wait.resume_count),
    )
        .hash(&mut h);
    if let Some(m) = tr.messages.last() {
        (true, &m.id, m.role, m.content.len(), m.tool_calls.len()).hash(&mut h);
        match m.tool_calls.last() {
            Some(t) => (true, t.status, t.expanded, t.summary_lines.len()).hash(&mut h),
            None => false.hash(&mut h),
        }
        (
            m.reasoning_summary.as_ref().map_or(0usize, String::len),
            m.reasoning_expanded,
            m.streaming,
            m.approval.is_some(),
            m.clarify.is_some(),
            m.attachments.len(),
            &m.error_card,
            &m.notice_detail,
            &m.notice_kind,
        )
            .hash(&mut h);
    } else {
        false.hash(&mut h);
    }
    h.finish()
}

pub(crate) fn can_auto_scroll(ws: &WingsWorkspace) -> bool {
    ws.options.state_preset.is_none()
        && ws.is_live_mode()
        && ws.shell.active_nav.is_native()
        && !ws.show_connect()
}

pub(crate) fn active_session_key(ws: &WingsWorkspace) -> Option<String> {
    let id = ws
        .workspace
        .active_session_id
        .as_deref()
        .or_else(|| ws.shell.active_tab().map(|tab| tab.id.as_str()))?;
    Some(format!("{}:{id}", ws.workspace.active_profile))
}

fn clarify_slot_mounted(ws: &WingsWorkspace) -> bool {
    ws.clarify_slot.target.as_ref().is_some_and(|(cid, qid)| {
        ws.workspace
            .transcript
            .messages
            .iter()
            .filter_map(|m| m.clarify.as_ref())
            .find(|c| c.id == *cid)
            .is_some_and(|c| c.questions.iter().any(|q| q.qid == *qid))
    })
}

fn is_active_tab_historical(cx: &App) -> bool {
    cx.try_global::<ProtocolClientGlobal>()
        .and_then(|g| g.0.tabs.get(g.0.selected))
        .is_some_and(|tab| tab.history.is_historical())
}

pub(crate) fn has_transcript_text_selection(ws: &WingsWorkspace, cx: &App) -> bool {
    (clarify_slot_mounted(ws) && !ws.clarify_input.read(cx).selected_range().is_empty())
        || ws.workspace.transcript.selection.has_selection()
}

#[cfg(test)]
impl WingsWorkspace {
    pub(crate) fn has_transcript_text_selection(&self, cx: &App) -> bool {
        has_transcript_text_selection(self, cx)
    }
}

/// Refreshes `historical` and transcript `text_selection` flags from live app state.
pub(crate) fn sync_gates(ws: &mut WingsWorkspace, cx: &App) {
    crate::workspace_actions::reply_glue::sync_active_read(ws, cx);
    selection_lineage::sync(ws, cx);
    ws.transcript_follow.set_historical(
        super::timeline_glue::navigation::historical(ws) || is_active_tab_historical(cx),
    );
    ws.transcript_follow
        .set_text_selection(has_transcript_text_selection(ws, cx));
}

/// Keeps cached transcript text-selection state aligned when the inline clarify input notifies.
pub(crate) fn observe_clarify(
    input: &Entity<ComposerInput>,
    cx: &mut Context<WingsWorkspace>,
) -> Subscription {
    cx.observe(input, |ws, input, cx| {
        let active = (clarify_slot_mounted(ws) && !input.read(cx).selected_range().is_empty())
            || ws.workspace.transcript.selection.has_selection();
        ws.transcript_follow.set_text_selection(active);
    })
}

/// Scrolls the transcript to the bottom, clearing any explicit reader hold,
/// re-pinning auto-follow, and hiding the scroll pill — unless viewing a
/// historical page or holding an active transcript text selection.
pub(crate) fn scroll_to_bottom(ws: &mut WingsWorkspace) {
    ws.workspace
        .transcript
        .selection
        .clear_if_unrecoverable(&ws.workspace.transcript.messages);
    if super::timeline_glue::navigation::historical(ws)
        && ws.workspace.transcript.selection.has_selection()
    {
        return;
    }
    ws.transcript_follow.quote.cancel();
    super::timeline_glue::navigation::latest(ws);
    let same_session =
        ws.transcript_follow.last_session_key.as_deref() == active_session_key(ws).as_deref();
    if same_session && ws.transcript_follow.is_historical() {
        return;
    }
    if !same_session {
        ws.transcript_follow.set_historical(false);
    }
    if let Some(key) = active_session_key(ws) {
        ws.transcript_follow.reading.forget(&key);
    }
    ws.transcript_follow.set_reader_hold(false);
    if !same_session
        || (!clarify_slot_mounted(ws) && !ws.workspace.transcript.selection.has_selection())
    {
        ws.transcript_follow.set_text_selection(false);
    } else if ws.workspace.transcript.selection.has_selection() {
        ws.transcript_follow.set_text_selection(true);
    }
    let offset_y = design(ws.transcript_scroll.offset().y);
    let max_y = design(ws.transcript_scroll.max_offset().y);
    if !ws
        .transcript_follow
        .scroll_to_bottom_unless_selecting(offset_y, max_y)
    {
        ws.workspace.composer.scrolled_up =
            !ws.transcript_follow.is_following_bottom() || ws.transcript_pill.is_visible();
        return;
    }
    super::older::cancel_reply_jump(ws);
    // `workspace_scroll::sync` arms `ScrollHandle::scroll_to_bottom()` on render
    // so `PageUp` or reader-hold gates can cancel `arm_bottom` before prepaint.
    ws.transcript_pill.hide();
    ws.workspace.composer.scrolled_up = false;
}

/// Computes the clamped vertical `ScrollHandle` offset bringing a message at
/// viewport-relative `rel_top` flush with the viewport top (`0.0` at top, `-max_y` at bottom).
pub(crate) fn message_jump_offset_y(
    raw_offset_y: f32,
    raw_max_y: f32,
    rel_top: f32,
) -> Option<f32> {
    if !rel_top.is_finite() {
        return None;
    }
    let (max_y, cur_y, _) = geometry(raw_offset_y, raw_max_y);
    if max_y <= 0.0 {
        return Some(0.0);
    }
    Some((cur_y - rel_top).clamp(-max_y, 0.0) + 0.0)
}

fn estimate_mounted_row_height(
    ws: &WingsWorkspace,
    idx: usize,
    rel_top: f32,
    cur_y: f32,
    max_y: f32,
    vp_h: f32,
) -> f32 {
    let tr = &ws.workspace.transcript;
    let tops = tr.message_tops.borrow();
    let adjacent_next = tr
        .messages
        .get(idx + 1)
        .filter(|m| !m.id.is_empty())
        .and_then(|m| tops.get(&m.id))
        .filter(|&t| t.is_finite() && t > rel_top);
    let any_next = tr.messages[idx + 1..]
        .iter()
        .filter(|m| !m.id.is_empty())
        .find_map(|m| tops.get(&m.id))
        .filter(|&t| t.is_finite() && t > rel_top);
    drop(tops);
    if let Some(nt) = adjacent_next {
        return (nt - rel_top).max(0.0);
    }
    let blocks_h = measured_message_height_px(tr, idx).filter(|&h| h > 0.0);
    let safe_vp = if vp_h.is_finite() && vp_h > 0.0 {
        vp_h
    } else {
        0.0
    };
    let rem = (safe_vp + max_y - (rel_top - cur_y)).max(0.0);
    if idx + 1 == tr.messages.len() {
        let m = &tr.messages[idx];
        let prose_only = m.tool_calls.is_empty()
            && m.error_card.is_none()
            && m.approval.is_none()
            && m.clarify.is_none();
        return if prose_only {
            blocks_h.unwrap_or(rem)
        } else {
            blocks_h.map_or(rem, |bh| rem.max(bh))
        };
    }
    blocks_h.unwrap_or_else(|| any_next.map_or(rem, |nt| (nt - rel_top).max(0.0)))
}

/// Jump using this transcript's measured tops, refining provisional positions after layout.
pub(crate) fn scroll_to_message_index(ws: &mut WingsWorkspace, idx: usize) {
    super::quote::jump(ws, idx);
}

/// Scrolls to `hit`, advancing within a tall row using its measured or proportional byte-offset
/// position. Returns `true` only when resolved against `message_tops` with mounted selectable
/// blocks (or a measured intra-row offset); returns `false` for `scroll_to_item` fallbacks,
/// synthetic tops with zero mounted blocks (so callers retry once mounted), or out-of-bounds hits.
pub(crate) fn scroll_to_message_find_match(ws: &mut WingsWorkspace, hit: &FindMatch) -> bool {
    ws.transcript_follow.quote.cancel();
    let idx = hit.message_index;
    let Some(msg_id) = ws
        .workspace
        .transcript
        .messages
        .get(idx)
        .map(|m| m.id.as_str())
    else {
        return false;
    };
    let same_session =
        ws.transcript_follow.last_session_key.as_deref() == active_session_key(ws).as_deref();
    let is_historical = same_session && ws.transcript_follow.is_historical();
    let cur = ws.transcript_scroll.offset();
    let offset_y = design(cur.y);
    let max_y = design(ws.transcript_scroll.max_offset().y);
    let visible_transcript = ws.shell.active_nav.is_native() && !ws.show_connect();
    let same_tops_scope =
        visible_transcript && crate::workspace_actions::reply_glue::has_matching_tops_scope(ws);
    let allow_tops = same_tops_scope && (same_session || !can_auto_scroll(ws));
    let rel_top = allow_tops
        .then(|| ws.workspace.transcript.message_tops.borrow().get(msg_id))
        .flatten();
    let mut intra_measured = false;
    let mounted_next = rel_top.and_then(|top| {
        let (clamped_max, cur_y, _) = geometry(offset_y, max_y);
        let vp_bounds = ws.transcript_scroll.bounds();
        let vp_top = design(vp_bounds.origin.y);
        let vp_h = design(vp_bounds.size.height);
        let tr = &ws.workspace.transcript;
        if vp_top.is_finite() && vp_h > 32.0 && !tr.find.query.is_empty() {
            let target = wings_transcript::find::marks::active_target_for(tr, hit);
            if let Some((mr, clip)) = wings_transcript::find::marks::resolve_active_rect(
                &tr.selection,
                &tr.find.query,
                &target,
            ) {
                let (mt, mb) = (design(mr.origin.y), design(mr.bottom()));
                let (clt, clb) = (design(clip.origin.y), design(clip.bottom()));
                let (check_t, check_b) = if clb > clt && (mt < clt || mb > clb) {
                    (clt, clb)
                } else {
                    (mt, mb)
                };
                let pad = 16.0_f32.min(vp_h * 0.25);
                if check_t >= vp_top + pad && check_b <= vp_top + vp_h - pad {
                    intra_measured = true;
                    return Some(cur_y);
                }
            }
        }
        let row_h = estimate_mounted_row_height(ws, idx, top, cur_y, clamped_max, vp_h);
        let measured = resolve_match_intra_offset_px(tr, hit);
        intra_measured = measured.is_some()
            || has_mounted_message_blocks(tr, idx)
            || wings_transcript::find::marks::has_mounted_find_blocks(&tr.selection, idx);
        let total = message_searchable_len_in(tr, idx);
        let target_rel =
            top + intra_row_scroll_offset(row_h, vp_h, measured, hit.byte_start, total);
        message_jump_offset_y(offset_y, max_y, target_rel)
    });
    let resolved = if let Some(next_y) = mounted_next {
        let (_, cur_y, _) = geometry(offset_y, max_y);
        let delta = next_y - cur_y;
        ws.transcript_follow
            .unpin_for_page_up(next_y, max_y, is_historical);
        ws.transcript_scroll.set_offset(point(cur.x, px(next_y)));
        if delta != 0.0 && delta.is_finite() {
            let tops = &ws.workspace.transcript.message_tops;
            tops.borrow_mut().shift(delta);
        }
        intra_measured
    } else {
        ws.transcript_follow
            .unpin_for_page_up(offset_y, max_y, is_historical);
        ws.transcript_scroll.scroll_to_item(idx);
        false
    };
    if can_auto_scroll(ws) {
        ws.workspace.composer.scrolled_up = true;
    }
    resolved
}

#[cfg(test)]
#[path = "prepend_selection_tests.rs"]
mod prepend_selection;

#[cfg(test)]
mod tests {
    use super::TranscriptFollowState;
    use crate::globals::ProtocolClientGlobal;
    use crate::install_test_guards;
    use crate::workspace::ConnectionMode;
    use crate::workspace::workspace_scroll::tests::{
        draw_frame, long_transcript_workspace, open_ws, push_msg, sample, scroll_pos,
        settled_state, step_s1,
    };
    use gpui::{BorrowAppContext, ScrollHandle, VisualTestContext, px};
    use wings_protocol::core::{ClarifyQuestionItem, Client, Phase};
    use wings_transcript::model::{ClarifyCardModel, MessageRole, TranscriptAction};
    use wings_transcript::view::ScrollPillState;

    #[test]
    fn reader_hold_gates_auto_scroll_dock_and_releases_back_to_follow() {
        let mut s = settled_state("default:s1", 10, 500.0);
        let sf = s.dock_height_cell();
        assert!(sf.get().1);
        assert!(s.set_reader_hold(true) && !s.set_reader_hold(true));
        assert!(s.is_reader_hold_active() && !s.is_at_bottom() && !s.is_following_bottom());
        assert!(!s.can_auto_follow() && !sf.get().1);

        let pill = ScrollPillState::default();
        let sh = ScrollHandle::new();
        let _ = super::super::record_dock(&pill, &sh, &sf, px(108.0), px(54.0));
        assert!(!sf.get().1);

        assert!(!step_s1(&mut s, 11, 2, false, -500.0, 800.0));
        assert!(!s.reconcile_post_layout(-500.0, 900.0));
        assert!(!step_s1(&mut s, 12, 3, true, -500.0, 900.0));
        assert!(!s.scroll_to_bottom_unless_selecting(-500.0, 900.0));
        // Shrinking to meet the current offset must not release explicit reader hold.
        assert!(!step_s1(&mut s, 12, 3, true, -500.0, 500.0) && s.is_reader_hold_active());

        assert!(s.set_reader_hold(false) && !s.set_reader_hold(false));
        assert!(s.is_at_bottom() && s.can_auto_follow() && sf.get().1);
        assert!(step_s1(&mut s, 13, 3, false, -500.0, 680.0));
        assert!(!s.reconcile_post_layout(-680.0, 680.0));

        // Deliberate scroll down to bottom releases explicit hold; session switch also clears it.
        assert!(s.set_reader_hold(true));
        assert!(!step_s1(&mut s, 14, 3, false, -680.0, 900.0) && s.is_reader_hold_active());
        assert!(!step_s1(&mut s, 14, 3, false, -900.0, 900.0) && !s.is_reader_hold_active());
        assert!(s.set_reader_hold(true));
        assert!(s.step(sample(Some("default:s2"), 1, 2, false, 0.0, 400.0)));
        assert!(!s.is_reader_hold_active() && s.can_auto_follow());
    }

    #[test]
    fn historical_mode_gates_auto_scroll_preserves_pin_and_resumes_on_release() {
        let mut s = TranscriptFollowState::default();
        let sf = s.dock_height_cell();
        assert!(s.set_historical(true) && !s.set_historical(true));
        assert!(s.is_historical() && s.is_at_bottom() && !s.is_following_bottom());
        assert!(!s.can_auto_follow() && !sf.get().1);
        assert!(!step_s1(&mut s, 10, 4, false, 0.0, 500.0));
        assert!(!step_s1(&mut s, 10, 4, false, -100.0, 500.0));
        assert!(!step_s1(&mut s, 10, 4, false, -20.0, 500.0));
        assert!(!s.reconcile_post_layout(-20.0, 650.0));
        assert!(!step_s1(&mut s, 11, 5, true, -20.0, 650.0));
        assert!(!s.scroll_to_bottom_unless_selecting(-20.0, 650.0));
        // Dock growth during historical browsing updates baseline without unpinning live follow.
        sf.set((54.0, sf.get().1));
        assert!(!step_s1(&mut s, 11, 5, false, -20.0, 650.0));
        sf.set((82.0, sf.get().1));
        assert!(!step_s1(&mut s, 11, 5, false, -20.0, 678.0) && s.is_pinned());

        assert!(s.set_historical(false));
        assert!(s.is_following_bottom() && s.can_auto_follow() && sf.get().1);
        assert!(step_s1(&mut s, 12, 6, false, -20.0, 720.0));
    }

    #[test]
    fn text_selection_gates_scroll_without_flipping_hold_and_respects_scroll_up() {
        let mut s = settled_state("default:s1", 10, 500.0);
        let sf = s.dock_height_cell();
        assert!(s.set_text_selection(true) && !s.set_text_selection(true));
        assert!(s.has_text_selection() && s.is_at_bottom() && s.is_following_bottom());
        assert!(!s.can_auto_follow() && !sf.get().1);
        assert!(!step_s1(&mut s, 11, 2, false, -500.0, 750.0));
        assert!(!s.reconcile_post_layout(-500.0, 820.0));
        assert!(!step_s1(&mut s, 12, 3, true, -500.0, 820.0));
        assert!(!s.scroll_to_bottom_unless_selecting(-500.0, 820.0));
        assert!(s.set_text_selection(false));
        assert!(s.can_auto_follow() && sf.get().1);
        assert!(step_s1(&mut s, 13, 3, false, -500.0, 900.0));
        assert!(!s.reconcile_post_layout(-900.0, 900.0));

        // Scrolling up while selecting still unpins so clearing selection stays parked.
        assert!(s.set_text_selection(true));
        assert!(!step_s1(&mut s, 13, 3, false, -300.0, 900.0) && !s.is_pinned());
        assert!(s.set_text_selection(false));
        assert!(!s.can_auto_follow() && !step_s1(&mut s, 14, 3, false, -300.0, 1000.0));
    }

    #[test]
    fn combined_gates_hold_until_every_gate_is_released() {
        let mut s = settled_state("default:s1", 10, 500.0);
        s.set_historical(true);
        s.set_reader_hold(true);
        s.set_text_selection(true);
        assert!(!step_s1(&mut s, 11, 2, false, -500.0, 600.0));
        s.set_historical(false);
        assert!(!s.can_auto_follow() && !step_s1(&mut s, 12, 2, false, -500.0, 700.0));
        s.set_reader_hold(false);
        assert!(!s.can_auto_follow() && !step_s1(&mut s, 13, 2, false, -500.0, 800.0));
        s.set_text_selection(false);
        assert!(s.can_auto_follow() && step_s1(&mut s, 14, 2, false, -500.0, 900.0));
    }

    #[gpui::test]
    fn live_reader_hold_historical_and_text_selection_gate_auto_scroll(
        cx: &mut gpui::TestAppContext,
    ) {
        install_test_guards();
        let mut loaded = long_transcript_workspace("hold-1", 18);
        if let Some(last) = loaded.transcript.messages.last_mut() {
            last.clarify = Some(ClarifyCardModel {
                id: "clr-hold".into(),
                prompt: "Confirm".into(),
                questions: vec![ClarifyQuestionItem {
                    qid: "q1".into(),
                    question: "Note".into(),
                    choices: Vec::new(),
                    multi_select: false,
                }],
            });
        }
        let (w, mut v) = open_ws(loaded, ConnectionMode::Connected, (1200.0, 600.0), cx);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        v.update(|_, cx| {
            let mut client = Client::new(tx);
            client.phase = Phase::Online;
            cx.set_global(ProtocolClientGlobal(client));
        });
        let su = |v: &VisualTestContext| {
            w.read_with(v, |ws, _| ws.workspace.composer.scrolled_up)
                .unwrap()
        };
        draw_frame(&mut v);
        let (m0, o0) = scroll_pos(&w, &v);
        assert!(m0 > px(100.0) && o0 == -m0 && !su(&v), "initial bottom");

        // 1. Historical page blocks streaming auto-scroll and ScrollToBottom until released.
        v.update(|_, cx| {
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
                g.0.tabs[0].history.historical = true
            });
        });
        draw_frame(&mut v);
        assert!(su(&v), "historical marks scrolled_up");
        push_msg(&w, &mut v, "h-1", MessageRole::Assistant, "Hist\n\nExtra");
        let (m1, o1) = scroll_pos(&w, &v);
        assert!(m1 > m0 && o1 == o0, "historical blocks growth");
        w.update(&mut v, |ws, win, cx| {
            ws.handle_transcript_action_in(TranscriptAction::ScrollToBottom, win, cx);
        })
        .unwrap();
        draw_frame(&mut v);
        assert_eq!(scroll_pos(&w, &v).1, o0, "historical blocks jump");
        v.update(|_, cx| {
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
                g.0.tabs[0].history.historical = false;
            });
        });
        push_msg(&w, &mut v, "h-2", MessageRole::Assistant, "Live\n\nExtra");
        let (m2, o2) = scroll_pos(&w, &v);
        assert!(m2 > m1 && o2 == -m2 && !su(&v), "historical release");

        // 2. Explicit reader hold gates growth; ScrollToBottom or set_reader_hold(false) releases.
        w.update(&mut v, |ws, _, _| {
            assert!(ws.set_reader_hold(true) && !ws.set_reader_hold(true));
            assert!(ws.reader_hold_active() && ws.workspace.composer.scrolled_up);
            assert!(!ws.transcript_follow.dock_height_cell().get().1);
        })
        .unwrap();
        push_msg(&w, &mut v, "r-1", MessageRole::Assistant, "Held\n\nExtra");
        let (m3, o3) = scroll_pos(&w, &v);
        assert!(m3 > m2 && o3 == o2 && su(&v), "hold blocks growth");
        w.update(&mut v, |ws, win, cx| {
            ws.handle_transcript_action_in(TranscriptAction::ScrollToBottom, win, cx);
            assert!(!ws.reader_hold_active());
        })
        .unwrap();
        draw_frame(&mut v);
        let (m3b, o3b) = scroll_pos(&w, &v);
        assert!(m3b == m3 && o3b == -m3b && !su(&v), "jump releases hold");
        w.update(&mut v, |ws, _, _| assert!(ws.set_reader_hold(true)))
            .unwrap();
        push_msg(&w, &mut v, "r-2", MessageRole::Assistant, "Held2\n\nExtra");
        let (m4, o4) = scroll_pos(&w, &v);
        assert!(m4 > m3b && o4 == o3b, "re-enabled hold blocks growth");
        w.update(&mut v, |ws, _, _| assert!(ws.set_reader_hold(false)))
            .unwrap();
        push_msg(&w, &mut v, "r-3", MessageRole::Assistant, "Free\n\nExtra");
        let (m5, o5) = scroll_pos(&w, &v);
        assert!(m5 > m4 && o5 == -m5 && !su(&v), "release resumes follow");

        // 3. Composer selection and collapsed clarify caret never block; clarify selection does.
        w.update(&mut v, |ws, _, cx| {
            ws.composer_input.update(cx, |i, cx| {
                i.set_text("draft", cx);
                i.select_all();
                cx.notify();
            });
        })
        .unwrap();
        push_msg(&w, &mut v, "s-0", MessageRole::Assistant, "Comp\n\nExtra");
        let (m6, o6) = scroll_pos(&w, &v);
        assert!(m6 > m5 && o6 == -m6, "composer selection must not pin");

        w.update(&mut v, |ws, win, cx| {
            let act = TranscriptAction::FocusClarifyInput("clr-hold".into(), "q1".into());
            ws.handle_transcript_action_in(act, win, cx);
            ws.clarify_input
                .update(cx, |i, cx| i.set_text("pick me", cx));
        })
        .unwrap();
        draw_frame(&mut v);
        let (m6b, o6b) = scroll_pos(&w, &v);
        assert_eq!(o6b, -m6b);
        push_msg(&w, &mut v, "s-1", MessageRole::Assistant, "Caret\n\nExtra");
        let (m7, o7) = scroll_pos(&w, &v);
        assert!(m7 > m6b && o7 == -m7, "collapsed caret must not pin");

        w.update(&mut v, |ws, _, cx| {
            ws.clarify_input.update(cx, |i, cx| {
                i.select_all();
                cx.notify();
            });
        })
        .unwrap();
        assert!(
            w.read_with(&v, |ws, _| {
                ws.transcript_follow.has_text_selection()
                    && !ws.transcript_follow.dock_height_cell().get().1
            })
            .unwrap(),
            "observer syncs selection before render"
        );
        push_msg(&w, &mut v, "s-2", MessageRole::Assistant, "Sel\n\nExtra");
        let (m8, o8) = scroll_pos(&w, &v);
        assert!(m8 > m7 && o8 == o7, "clarify selection blocks growth");
        w.update(&mut v, |ws, win, cx| {
            assert!(ws.set_reader_hold(true));
            ws.handle_transcript_action_in(TranscriptAction::ScrollToBottom, win, cx);
            assert!(!ws.reader_hold_active(), "jump still clears hold");
        })
        .unwrap();
        draw_frame(&mut v);
        assert_eq!(scroll_pos(&w, &v).1, o7, "selection blocks jump");

        w.update(&mut v, |ws, _, cx| {
            ws.clarify_input
                .update(cx, |i, cx| i.set_text("pick me!", cx));
        })
        .unwrap();
        push_msg(&w, &mut v, "s-3", MessageRole::Assistant, "Clear\n\nExtra");
        let (m9, o9) = scroll_pos(&w, &v);
        assert!(m9 > m8 && o9 == -m9, "clearing selection resumes follow");

        // Out-of-bounds tab selection and empty tabs never panic in `is_active_tab_historical`.
        v.update(|_, cx| {
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.selected = usize::MAX);
            assert!(!super::is_active_tab_historical(cx));
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.tabs.clear());
            assert!(!super::is_active_tab_historical(cx));
        });
    }

    #[gpui::test]
    fn scroll_to_message_index_disarms_follow_and_keeps_scroll_handle(
        cx: &mut gpui::TestAppContext,
    ) {
        install_test_guards();
        let loaded = long_transcript_workspace("jump-1", 12);
        let (w, mut v) = open_ws(loaded, ConnectionMode::Connected, (1200.0, 600.0), cx);
        draw_frame(&mut v);
        let (handle0, bounds0, max0) = w
            .read_with(&v, |ws, _| {
                (
                    ws.transcript_scroll.clone(),
                    ws.transcript_scroll.bounds(),
                    ws.transcript_scroll.max_offset(),
                )
            })
            .unwrap();
        assert!(max0.y > px(0.0));

        w.update(&mut v, |ws, _, _| {
            super::scroll_to_bottom(ws);
            assert!(ws.transcript_follow.is_pinned() && ws.transcript_follow.is_pending_bottom());
            super::scroll_to_message_index(ws, 999);
            assert!(ws.transcript_follow.is_pinned() && ws.transcript_follow.is_pending_bottom());

            super::scroll_to_message_index(ws, 2);
            assert!(!ws.transcript_follow.is_pinned());
            assert!(!ws.transcript_follow.is_pending_bottom());
            assert!(!ws.transcript_follow.dock_height_cell().get().1);
            assert!(ws.workspace.composer.scrolled_up);
            assert_eq!(ws.transcript_scroll.bounds(), bounds0);
            assert_eq!(ws.transcript_scroll.max_offset(), max0);
            ws.transcript_scroll
                .set_offset(gpui::point(px(0.0), px(-12.0)));
        })
        .unwrap();
        assert_eq!(handle0.offset().y, px(-12.0));
        draw_frame(&mut v);
        assert!(
            !w.read_with(&v, |ws, _| ws.transcript_follow.is_pinned())
                .unwrap()
        );
    }
}
