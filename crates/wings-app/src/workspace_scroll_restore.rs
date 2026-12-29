//! Reading positions kept per chat, so returning to a chat shows what the reader was looking at.
//!
//! A position holds the first visible text of a reply, that reply, and their distances from the
//! viewport top. They survive older pages and pictures loading above and new output below. The
//! distance from the bottom is the fallback when that reply is not loaded. Nothing here requests
//! data.

use super::hold::active_session_key;
use super::{ROUNDING_EPSILON_PX, ScrollSample, TranscriptFollowState, geometry};
use crate::workspace::WingsWorkspace;
use gpui::point;
use std::cell::Cell;
use std::rc::Rc;
use wings_transcript::LineAnchor;
use wings_transcript::model::{MessageRole, TranscriptMessage, TranscriptState};
use wings_ui::scale::{design, px};

/// Chats remembered per window; the least recently read is dropped first.
const MAX_POSITIONS: usize = 120;
/// Layout passes a restore may take before it stops correcting.
const MAX_RESTORE_FRAMES: u8 = 15;
/// Movement below this is layout rounding.
const SETTLED_PX: f32 = 0.5;

#[derive(Clone, Debug, PartialEq)]
struct ReadingAnchor {
    id: String,
    created_at_ms: Option<i64>,
    y: f32,
}

#[derive(Clone, Debug, PartialEq)]
struct ReadingPosition {
    scale: f32,
    line: Option<LineAnchor>,
    anchor: Option<ReadingAnchor>,
    from_bottom: f32,
    offset_y: f32,
}

#[derive(Clone, Debug)]
struct Restore {
    target: ReadingPosition,
    applied_y: f32,
    frames: u8,
    apply_now: bool,
}

/// A hidden split tab keeps only its last reading anchor, not an offscreen
/// transcript, editor or any input handlers. Recheck the session on restore.
pub(crate) struct Bookmark(String, ReadingPosition);
impl Bookmark {
    pub(crate) fn capture(ws: &WingsWorkspace) -> Option<Self> {
        let key = active_session_key(ws)?;
        let reading = &ws.transcript_follow.reading;
        let (_, pin) = reading.saved.iter().find(|(k, _)| k == &key)?;
        Some(Self(key, pin.clone()))
    }
    pub(crate) fn apply(self, ws: &mut WingsWorkspace) {
        if active_session_key(ws).as_ref() == Some(&self.0) {
            ws.transcript_follow.reading.save(&self.0, self.1);
        }
    }
}

/// Saved positions and the restore in progress.
#[derive(Clone, Debug, Default)]
pub(crate) struct ReadingPositions {
    saved: Vec<(String, ReadingPosition)>,
    restore: Option<Restore>,
    /// The offset of the frame being drawn. The places of the lines belong to it.
    drawn_y: f32,
    /// Accumulated `ScrollHold::prepaint` shift awaiting post-layout reconciliation.
    held: Rc<Cell<f32>>,
}

impl ReadingPositions {
    pub(super) fn held_slot(&self) -> Rc<Cell<f32>> {
        Rc::clone(&self.held)
    }

    pub(super) fn take_held(&self) -> f32 {
        self.held.replace(0.0)
    }
    pub(super) fn is_restoring(&self) -> bool {
        self.restore.is_some()
    }

    pub(super) fn cancel_restore(&mut self) {
        self.restore = None;
    }

    pub(super) fn forget(&mut self, key: &str) {
        self.saved.retain(|(k, _)| k != key);
    }

    fn save(&mut self, key: &str, position: ReadingPosition) {
        let last = self.saved.last();
        if last.is_some_and(|(k, p)| k == key && *p == position) {
            return;
        }
        self.forget(key);
        if self.saved.len() >= MAX_POSITIONS {
            self.saved.remove(0);
        }
        self.saved.push((key.to_owned(), position));
    }
}

impl TranscriptFollowState {
    /// Rows of height `by` were added above the viewport, which moved with what it shows.
    pub(super) fn shift_down(&mut self, by: f32) {
        self.last_offset_y -= by;
        self.last_max_y += by;
        self.reading.drawn_y -= by;
        if let Some(restore) = &mut self.reading.restore {
            restore.applied_y -= by;
        }
        if let Some(key) = self.last_session_key.as_ref()
            && let Some((_, saved)) = self.reading.saved.iter_mut().rev().find(|(k, _)| k == key)
        {
            saved.offset_y -= by;
        }
    }

    /// Starts restoring `s`'s chat when it was last left above the bottom.
    pub(super) fn begin_restore(&mut self, s: &ScrollSample<'_>) -> bool {
        let Some(target) = s.session_key.and_then(|key| {
            let found = self.reading.saved.iter().find(|(k, _)| k == key);
            found.map(|(_, p)| p.clone())
        }) else {
            return false;
        };
        self.last_session_key = s.session_key.map(str::to_owned);
        (self.last_content_sig, self.last_message_count) = (s.content_sig, s.message_count);
        self.last_trailing_user = s.trailing_is_user;
        (self.last_max_y, self.last_offset_y) = (geometry(s.offset_y, s.max_y).0, target.offset_y);
        (self.initialized, self.pinned) = (true, false);
        (self.pending_bottom, self.arm_bottom) = (false, false);
        self.gates.hold.set(false);
        self.sync_pin();
        self.reading.restore = Some(Restore {
            applied_y: target.offset_y,
            target,
            frames: 0,
            apply_now: true,
        });
        true
    }
}

/// Moves the viewport to a restore's first estimate and notes the offset this frame is drawn at.
pub(super) fn before_layout(ws: &mut WingsWorkspace) {
    apply_first_estimate(ws);
    ws.transcript_follow.reading.drawn_y = design(ws.transcript_scroll.offset().y);
}

fn apply_first_estimate(ws: &mut WingsWorkspace) {
    let Some(restore) = ws.transcript_follow.reading.restore.as_mut() else {
        return;
    };
    if !std::mem::take(&mut restore.apply_now) {
        return;
    }
    let y = restore.applied_y;
    let x = ws.transcript_scroll.offset().x;
    ws.transcript_scroll.set_offset(point(x, px(y)));
}

/// Corrects a restore against the finished layout, or records where the reader is now.
/// Returns `true` when the viewport moved and needs another frame.
pub(super) fn after_layout(ws: &mut WingsWorkspace) -> bool {
    let key = active_session_key(ws);
    if key.is_none() || key != ws.transcript_follow.last_session_key {
        return false;
    }
    // A key pressed or a wheel turned right after the frame was drawn has moved the offset, while the
    // lines are where they were: holding them would undo it. The next frame looks again.
    let (max_y, cur_y, _) = current_geometry(ws);
    let drawn_y = ws.transcript_follow.reading.drawn_y.clamp(-max_y, 0.0);
    let moved = (cur_y - drawn_y).abs() > ROUNDING_EPSILON_PX;
    if moved && !ws.transcript_follow.is_following_bottom() {
        return false;
    }
    if (ws.transcript_follow.reading.is_restoring() || hold_visible_reply(ws, &key)) && correct(ws)
    {
        return true;
    }
    if let Some(key) = key
        && !ws.transcript_follow.is_historical()
    {
        record(ws, &key);
    }
    false
}

/// Holds what is being read when anything above it changes height. Declines when following the
/// bottom, when the reader moved since the last layout, or when that reply is no longer drawn.
fn hold_visible_reply(ws: &mut WingsWorkspace, key: &Option<String>) -> bool {
    let follow = &ws.transcript_follow;
    if follow.is_following_bottom() || follow.is_historical() {
        return false;
    }
    let mut saved = follow.reading.saved.iter().rev();
    let Some((_, target)) = saved.find(|(k, _)| Some(k) == key.as_ref()) else {
        return false;
    };
    let (max_y, cur_y, _) = current_geometry(ws);
    // At the very top there is nothing above the reader to compensate for.
    // Expanding work before the first reply must leave its disclosure reachable.
    if cur_y.abs() <= ROUNDING_EPSILON_PX && target.offset_y.abs() <= ROUNDING_EPSILON_PX {
        return false;
    }
    // A pre-zoom line is in different units. The virtual list held the body
    // during layout; do not move it again to match the old text baseline.
    if target.scale != wings_ui::scale::interface_scale() {
        return false;
    }
    let still = (cur_y - target.offset_y.clamp(-max_y, 0.0)).abs() <= ROUNDING_EPSILON_PX;
    let anchor = target.anchor.as_ref();
    if !still || anchor.is_none_or(|a| anchor_top(&ws.workspace.transcript, a).is_none()) {
        return false;
    }
    let target = target.clone();
    ws.transcript_follow.reading.restore = Some(Restore {
        target,
        applied_y: cur_y,
        frames: 0,
        apply_now: false,
    });
    true
}

fn record(ws: &mut WingsWorkspace, key: &str) {
    if ws.transcript_follow.is_following_bottom() {
        ws.transcript_follow.reading.forget(key);
        return;
    }
    let (max_y, offset_y, from_bottom) = current_geometry(ws);
    if max_y <= 0.0 {
        return;
    }
    let view_h = design(ws.transcript_scroll.bounds().size.height);
    let anchor = visible_reply(&ws.workspace.transcript, view_h);
    let view = ws.transcript_scroll.bounds();
    let position = ReadingPosition {
        scale: wings_ui::scale::interface_scale(),
        line: ws.workspace.transcript.selection.first_line(view),
        anchor,
        from_bottom,
        offset_y,
    };
    ws.transcript_follow.reading.save(key, position);
}

fn correct(ws: &mut WingsWorkspace) -> bool {
    let (max_y, cur_y, _) = current_geometry(ws);
    let Some(restore) = ws.transcript_follow.reading.restore.as_mut() else {
        return false;
    };
    // Only layout may move the viewport during a restore; anything else is the reader.
    if (cur_y - restore.applied_y.clamp(-max_y, 0.0)).abs() > ROUNDING_EPSILON_PX {
        ws.transcript_follow.reading.cancel_restore();
        return false;
    }
    let target = &restore.target;
    let tr = &ws.workspace.transcript;
    let view = ws.transcript_scroll.bounds();
    let line = target.line.as_ref();
    let moved = line.and_then(|l| tr.selection.line_moved(l, view));
    let reply = || {
        let anchor = target.anchor.as_ref()?;
        Some(anchor_top(tr, anchor)? - anchor.y)
    };
    let anchored = moved.or_else(reply).map(|by| cur_y - by);
    let wanted = anchored
        .unwrap_or(target.from_bottom - max_y)
        .clamp(-max_y, 0.0);
    restore.frames += 1;
    if (wanted - cur_y).abs() <= SETTLED_PX || restore.frames > MAX_RESTORE_FRAMES {
        ws.transcript_follow.reading.cancel_restore();
        return false;
    }
    restore.applied_y = wanted;
    ws.transcript_follow.last_offset_y = wanted;
    let x = ws.transcript_scroll.offset().x;
    ws.transcript_scroll.set_offset(point(x, px(wanted)));
    true
}

fn current_geometry(ws: &WingsWorkspace) -> (f32, f32, f32) {
    geometry(
        design(ws.transcript_scroll.offset().y),
        design(ws.transcript_scroll.max_offset().y),
    )
}

/// First reply reaching into the viewport, with its top relative to the viewport top.
fn visible_reply(tr: &TranscriptState, view_h: f32) -> Option<ReadingAnchor> {
    let tops = tr.message_tops.borrow();
    let mut found = None;
    // The first drawn row starts above the viewport, so no earlier one reaches into it.
    for m in tr.messages.iter().skip(tops.first_drawn()) {
        let Some(top) = tops.get(&m.id).filter(|t| t.is_finite()) else {
            continue;
        };
        if top >= view_h {
            break;
        }
        let reply = m.role == MessageRole::Assistant;
        if top <= 0.0 {
            // Only the last row starting above the viewport can reach into it.
            found = reply.then_some((m, top));
        } else if reply {
            found = found.or(Some((m, top)));
            break;
        }
    }
    found.map(|(m, y)| ReadingAnchor {
        id: m.id.clone(),
        created_at_ms: m.created_at_ms,
        y,
    })
}

fn anchor_top(tr: &TranscriptState, anchor: &ReadingAnchor) -> Option<f32> {
    let tops = tr.message_tops.borrow();
    let top = tops.get(&anchor.id).or_else(|| {
        // A chat loaded again gives its rows new ids but keeps their times.
        let at = anchor.created_at_ms?;
        let same = |m: &&TranscriptMessage| {
            m.role == MessageRole::Assistant && m.created_at_ms == Some(at)
        };
        tops.get(&tr.messages.iter().find(same)?.id)
    })?;
    top.is_finite().then_some(top)
}

#[cfg(test)]
#[path = "workspace_scroll_restore_tests.rs"]
mod tests;
