//! A quoted message is centered in its own transcript. Windowed row tops can
//! still be estimates at click time; refine them only with this window's layout.
use super::hold::{active_session_key, can_auto_scroll, message_jump_offset_y};
use super::{ROUNDING_EPSILON_PX, WingsWorkspace, geometry, older};
use crate::workspace_actions::reply_glue::has_matching_tops_scope;
use gpui::{App, point};
use wings_protocol::core::history::scheduled_report::delivery as scheduled_delivery;
use wings_tokens::generated::spacing::{
    PORTAL_CONVERSATION_PROMPT_CLEARANCE, PORTAL_CONVERSATION_TURN_GAP,
};
use wings_transcript::find::{has_mounted_message_blocks, measured_message_height_px};
use wings_transcript::model::{MessageRole, TranscriptMessage};
use wings_transcript::view::{USER_BUBBLE_CLAMP_MAX_HEIGHT, USER_BUBBLE_PADDING_Y};
use wings_ui::scale::{chat, design, px};

// The pin sits one pixel below the viewport edge. Leave room for snapping.
const PIN_INSET: f32 = 1.0 + ROUNDING_EPSILON_PX;
const MAX_LAYOUTS: u8 = 8;

#[derive(Clone, Debug, Default)]
pub(super) struct QuoteState {
    // Capture the binding that supplied the painted rows, not the binding
    // active on the first layout *after* the click (it may already be new).
    binding: Option<(u64, u64)>,
    pending: Option<Box<Pending>>,
}

impl QuoteState {
    pub(super) fn cancel(&mut self) {
        self.pending = None;
    }
}

#[derive(Clone, Debug)]
struct Pending {
    generation: u64,
    session: Option<String>,
    historical: bool,
    reveal_epoch: u64,
    revision: u64,
    id: String,
    target: Target,
    offset: f32,
    total: f32,
    remaining: u8,
}

#[derive(Clone, Copy, Debug)]
struct Target {
    index: usize,
    prompt: Option<usize>,
}

fn total(ws: &WingsWorkspace) -> f32 {
    ws.transcript_follow
        .window_metrics
        .active()
        .map_or(0.0, |m| m.total_height())
}

fn displayed_binding(ws: &WingsWorkspace, cx: &App) -> Option<(u64, u64)> {
    older::displayed_tab(ws, cx).map(|t| (t.view_id, t.binding))
}

pub(super) fn before_layout(ws: &mut WingsWorkspace, cx: &App) {
    let binding = displayed_binding(ws, cx);
    let quote = &mut ws.transcript_follow.quote;
    // Manual offset changes before prepaint are not scroll-anchor adjustments.
    if quote.binding != binding
        || quote.pending.as_ref().is_some_and(|p| {
            (design(ws.transcript_scroll.offset().y) - p.offset).abs() > ROUNDING_EPSILON_PX
        })
    {
        quote.cancel();
    }
    quote.binding = binding;
}

pub(super) fn jump(ws: &mut WingsWorkspace, index: usize) {
    let tr = &ws.workspace.transcript;
    let Some(msg) = tr.messages.get(index) else {
        return;
    };
    let was_pending = ws
        .transcript_follow
        .quote
        .pending
        .as_ref()
        .is_some_and(|p| p.target.index == index && p.id == msg.id);
    ws.transcript_follow.quote.cancel();
    if !ws.shell.active_nav.is_native() || ws.show_connect() || msg.id.is_empty() {
        return;
    }
    let session = active_session_key(ws);
    let same_session = ws.transcript_follow.last_session_key == session;
    if can_auto_scroll(ws) && !same_session {
        return;
    }
    let id = msg.id.clone();
    let revision = tr.messages.revision();
    let mounted = has_mounted_message_blocks(tr, index);
    // Resolve the prompt once, never by walking the transcript on every layout.
    let prompt = if tr.prompt_ui.unpinned {
        None
    } else {
        (0..=index)
            .rev()
            .find(|&i| is_pinnable_prompt(&tr.messages[i]))
    };
    let target = Target { index, prompt };
    older::cancel_reply_jump(ws);
    if let Some(key) = &session {
        ws.transcript_follow.reading.forget(key);
    }
    let historical = same_session && ws.transcript_follow.is_historical();
    let moved = target.align(ws, historical);
    if moved.is_none() {
        // This is a single-child scroller: a deferred item-index scroll
        // cannot target a message and could survive the original binding.
        ws.transcript_follow.unpin_for_page_up(
            design(ws.transcript_scroll.offset().y),
            design(ws.transcript_scroll.max_offset().y),
            historical,
        );
    }
    if !can_auto_scroll(ws) {
        return;
    }
    ws.workspace.composer.scrolled_up = true;
    // Re-check once after layout whenever the jump moved (or replaces an unsettled jump to the
    // same row): even a mounted row can shift `max_offset` when the jump changes viewport height.
    if moved != Some(false) || !mounted || was_pending {
        ws.transcript_follow.quote.pending = Some(Box::new(Pending {
            generation: ws.live.connection_generation,
            session,
            historical,
            reveal_epoch: ws.timeline.reveal.epoch(),
            revision,
            id,
            target,
            offset: design(ws.transcript_scroll.offset().y),
            total: total(ws),
            remaining: MAX_LAYOUTS,
        }));
    }
}

/// Only a real layout can confirm a jump. A synchronously shifted `message_tops`
/// before prepaint is not evidence that the new row has actually mounted.
pub(super) fn after_layout(ws: &mut WingsWorkspace, cx: &App) -> bool {
    let Some(mut p) = ws.transcript_follow.quote.pending.take() else {
        return false;
    };
    let tr = &ws.workspace.transcript;
    let tf = &ws.transcript_follow;
    if tf.quote.binding != displayed_binding(ws, cx)
        || ws.live.connection_generation != p.generation
        || active_session_key(ws) != p.session
        || tf.is_historical() != p.historical
        || tf.after_whole.is_some()
        || tf.is_following_bottom()
        || tf.is_pending_bottom()
        || tf.is_reader_hold_active()
        || tf.reading.is_restoring()
        || tf.gates.text_selection
        || tr.selection.is_dragging()
        || tr.scrollbar.is_dragging()
        || ws.timeline.reveal.epoch() != p.reveal_epoch
        || tr.selection.reply_highlight_target().as_deref() != Some(p.id.as_str())
        || tr
            .messages
            .changed_since(p.revision)
            .is_some_and(|from| from <= p.target.index)
    {
        return false;
    }
    let height = total(ws);
    let shift = design(ws.transcript_scroll.offset().y) - p.offset;
    if shift.abs() > ROUNDING_EPSILON_PX {
        if (height - p.total).abs() <= ROUNDING_EPSILON_PX {
            return false;
        }
        // ScrollHold moved the handle when provisional heights changed.
        tr.message_tops.borrow_mut().shift(shift);
    }
    let aligned = p.target.align(ws, p.historical);
    let moved = aligned == Some(true);
    p.remaining -= 1;
    if p.remaining > 0
        && (aligned != Some(false)
            || !has_mounted_message_blocks(&ws.workspace.transcript, p.target.index))
    {
        p.offset = design(ws.transcript_scroll.offset().y);
        p.total = height;
        ws.transcript_follow.quote.pending = Some(p);
    }
    moved
}

impl Target {
    /// None means geometry isn't available yet. Keep the tops in step with
    /// the handle so a second jump before prepaint sees the same coordinates.
    fn align(self, ws: &mut WingsWorkspace, historical: bool) -> Option<bool> {
        if !has_matching_tops_scope(ws) {
            return None;
        }
        let tr = &ws.workspace.transcript;
        let top = tr
            .message_tops
            .borrow()
            .get(&tr.messages.get(self.index)?.id)?;
        let at = ws.transcript_scroll.offset();
        let (max, cur, _) = geometry(design(at.y), design(ws.transcript_scroll.max_offset().y));
        let viewport = design(ws.transcript_scroll.bounds().size.height);
        if !viewport.is_finite() || viewport <= 0. {
            return None;
        }
        let row_height = height(ws, self.index, top);
        let center = ((viewport - row_height) * 0.5).max(0.0);
        let clearance = self.clearance(ws);
        let desired = if clearance < viewport {
            center.max(clearance)
        } else {
            center
        };
        let mut next = message_jump_offset_y(cur, max, top - desired)?;
        if next.abs() <= ROUNDING_EPSILON_PX {
            next = 0.0;
        }
        let delta = next - cur;
        ws.transcript_follow
            .unpin_for_page_up(next, max, historical);
        if delta != 0.0 {
            ws.transcript_scroll.set_offset(point(at.x, px(next)));
            tr.message_tops.borrow_mut().shift(delta);
        }
        Some(delta.abs() > ROUNDING_EPSILON_PX)
    }

    fn clearance(self, ws: &WingsWorkspace) -> f32 {
        let tr = &ws.workspace.transcript;
        let Some(i) = self.prompt else {
            return 0.0;
        };
        if i == self.index {
            return PIN_INSET;
        }
        let u = &tr.messages[i];
        let Some(top) = tr.message_tops.borrow().get(&u.id) else {
            return 0.0;
        };
        let mut h = height(ws, i, top);
        if !u.content.trim().is_empty() && !u.attachments.is_empty() {
            // Attachments beneath a bubble scroll away; only the bubble pins.
            let cap = if u.facts.whole {
                measured_message_height_px(tr, i)
            } else {
                Some(chat(USER_BUBBLE_CLAMP_MAX_HEIGHT))
            };
            if let Some(cap) = cap {
                h = h.min(cap + user_bubble_chrome(u));
            }
        }
        h + PIN_INSET
    }
}

fn height(ws: &WingsWorkspace, index: usize, top: f32) -> f32 {
    let tr = &ws.workspace.transcript;
    if let Some(m) = ws.transcript_follow.window_metrics.active()
        && m.windows(tr.messages.len())
        && index < m.measured_len()
        && design(m.measured_width() - ws.transcript_scroll.bounds().size.width).abs() <= 0.5
    {
        let h = m.row_top_offset(index + 1) - m.row_body_top(index);
        if h.is_finite() && h > 0. {
            return h;
        }
    }
    // In a short transcript there are no window metrics. Exclude the
    // margin above the next turn from the height of the message itself.
    let msg = &tr.messages[index];
    if let Some(next) = tr.messages.get(index + 1)
        && let Some(y) = tr.message_tops.borrow().get(&next.id)
    {
        let turn = PORTAL_CONVERSATION_TURN_GAP;
        let pad = PORTAL_CONVERSATION_PROMPT_CLEARANCE;
        let gap = match (msg.role, next.role) {
            (MessageRole::User, MessageRole::User) => turn - 2. * pad,
            (MessageRole::Assistant, MessageRole::User) if !msg.content.trim().is_empty() => turn,
            (MessageRole::User, _) | (_, MessageRole::User) => turn - pad,
            _ => 0.,
        };
        let h = y - top - gap;
        if h.is_finite() && h > 0. {
            return h;
        }
    }
    measured_message_height_px(tr, index).unwrap_or_default()
}

fn is_pinnable_prompt(m: &TranscriptMessage) -> bool {
    if m.role != MessageRole::User || m.facts.unpinned || m.facts.editing {
        return false;
    }
    if !m.streaming && scheduled_delivery(&m.content, !m.attachments.is_empty()).is_some() {
        return false;
    }
    !m.content.trim().is_empty()
        || (!m.attachments.is_empty() && m.attachments.iter().all(|a| !a.is_image))
}

fn user_bubble_chrome(u: &TranscriptMessage) -> f32 {
    let chrome = 2.0 * (USER_BUBBLE_PADDING_Y + 1.0 + PORTAL_CONVERSATION_PROMPT_CLEARANCE);
    let reply = if u.reply_to.is_some() { 28.0 } else { 0.0 };
    let branch = if u.branch_label.is_some() {
        chat(20.0) + 12.0
    } else {
        0.0
    };
    chrome + reply + branch
}
