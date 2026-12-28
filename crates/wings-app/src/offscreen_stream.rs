//! Do not ask for a frame just to replace one clipped line of a running reply.
//! In particular, neither a reader hold nor a large scroll range proves that
//! the beginning of a long reply is outside the viewport.

use super::{ChatLook, Ws};
use crate::globals::ProtocolClientGlobal as Pcg;
use gpui::{Bounds, Context, Pixels, Size, Window};
use wings_protocol::core::Phase;
use wings_tokens::generated::{font_size, spacing};
use wings_transcript::model::{LinkHoverState, MessageRole, TranscriptMessage, WaitRowModel};
use wings_ui::direction::TextDirection;
use wings_ui::scale::{cache_key, chat_px, design, device_scale, px};

/// The viewport used to build the chat. Reject even a pending geometry change.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Held {
    bounds: Bounds<Pixels>,
    offset: Pixels,
    size: Size<Pixels>,
    scale: (u32, u16, u32, TextDirection),
    device: f32,
    owner: (u64, u64, u64, u128),
}

impl Held {
    pub(super) fn capture(ws: &Ws, window: &Window, cx: &Context<Ws>) -> Option<Self> {
        let follow = &ws.transcript_follow;
        if follow.is_following_bottom()
            || follow.is_pending_bottom()
            || follow.is_historical()
            || !ws.workspace.transcript.busy
            || ws.live.multi_window_pinned
        {
            return None;
        }
        let client = &cx.try_global::<Pcg>()?.0;
        let tab = client.tabs.get(client.selected)?;
        let (view, _, approval) = ws.live.last_timeline_rev?;
        if view != tab.view_id || approval != client.approval_revision {
            return None;
        }
        Some(Self {
            bounds: ws.transcript_scroll.bounds(),
            offset: ws.transcript_scroll.offset().y,
            size: window.viewport_size(),
            scale: cache_key(),
            device: device_scale(window),
            owner: (
                view,
                tab.binding,
                ws.live.connection_generation,
                client.sidebar_epoch.as_u128(),
            ),
        })
    }
}

/// Bound both the comparison and shaping work independently of reply and history length.
const MAX_LINE: usize = 256;

/// Only the simple paragraph path. Exclude markup, URLs, controls and changes
/// of direction. Changing line count would also change the scrollbar range.
fn fits(text: &str, width: Pixels, window: &Window) -> bool {
    if text.len() > MAX_LINE
        || !text.starts_with(|c: char| c.is_ascii_alphanumeric())
        || !text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b',' | b':'))
    {
        return false;
    }
    let mut run = window.text_style().to_run(text.len());
    run.font.family = wings_ui::faces::body();
    run.font.weight = wings_ui::Theme::weight_regular();
    let size = chat_px(font_size::PORTAL_TYPE_BODY_SIZE);
    let line = window.text_system().layout_line(text, size, &[run], None);
    line.width.ceil() + px(2.0 * spacing::PORTAL_COMPOSER_INSET) + size < width
}

/// Expected result of a single projection. No persistent copy of the reply.
#[derive(Debug)]
pub(crate) struct Offscreen {
    expected: Box<TranscriptMessage>,
    count: usize,
    wait: WaitRowModel,
}

fn quiet(ws: &Ws, cx: &Context<Ws>) -> bool {
    let t = &ws.workspace.transcript;
    let cp = &ws.workspace.composer;
    ws.panes.chat_shown.get()
        && !ws.panes.chat.read(cx).due
        // Other panes issue their own notices. A hidden sidebar may remain due
        // indefinitely, and a visible status update already draws the window.
        && !ws.shell.overview_open
        && !ws.subagent_hover.is_active()
        && !crate::prompt_suggestion_glue::has_blocking_overlay(ws)
        && !ws.workspace.sidebar.is_searching()
        && !cp.speak_replies
        && !crate::speech_glue::manual::state(ws, cx.entity_id(), cx).0
        // Only check an empty status stack: has_dock otherwise walks its rows.
        && cp.subagents.live.is_empty()
        && cp.status_stack.background.is_empty()
        && cp.status_stack.previews.is_empty()
        && !crate::status_stack_glue::has_dock(cp)
        && cp.busy
        && t.busy
        && !t.session_loading
        // Bound the additional ChatLook comparison even for a long history.
        && t.prompt_ui.seconds.capacity() <= 64
        && t.prompt_ui.jobs.is_empty() && t.prompt_ui.opened.is_empty()
        && t.connection_ui == Default::default()
        && t.approval_ui == Default::default()
        && t.active_tool_card.is_none()
        && t.provider_wait.is_none()
        && t.error_banner.is_none()
        && t.wait.settling
        && !t.wait.compacting
        && t.wait.drafting_verb.is_none()
        && t.active_hover == LinkHoverState::None
        && !t.timeline.is_visible()
        && !t.scrollbar.is_visible()
        && ws.transcript_pill.is_visible()
        && !t.find.open
        // Composer focus can clear hit targets after paint. A redraw on the
        // next mouse-down comes too late to anchor that drag.
        && t.selection.has_prepainted_frame()
        && !t.selection.has_selection()
        && !t.selection.is_dragging()
        && !t.selection.has_context_menu()
        && t.selection.reply_highlight_target().is_none()
}

impl Offscreen {
    pub(crate) fn check(ws: &Ws, w: &Window, cx: &Context<Ws>) -> Option<Self> {
        let (held, revision) = ws.panes.held.get()?;
        if Held::capture(ws, w, cx)? != held
            || !w.is_visible()
            || w.is_a11y_active()
            || !quiet(ws, cx)
        {
            return None;
        }
        let tr = &ws.workspace.transcript;
        let count = tr.messages.len();
        let last = tr.messages.last()?;
        let metrics = ws.transcript_follow.window_metrics.active()?;
        let slice = metrics.last_slice()?;
        let tops = tr.message_tops.borrow();
        let height = design(held.bounds.size.height);
        let top = tops.get(&last.id)?;
        // The final row is always in the measured-on-this-pass suffix, not in
        // `visible`. Require both its actual top and a trailing spacer before it.
        if !tops.is_complete()
            || !height.is_finite()
            || height <= 0.0
            || !top.is_finite()
            || top <= height
            || slice.count != count
            || slice.unmeasured_start != count - 1
            || slice.trailing <= 0.0
            || metrics.measured_len() != count
            || metrics.measured_width() != held.bounds.size.width
            || tr
                .messages
                .changed_since(revision)
                .is_some_and(|i| i != count - 1)
        {
            return None;
        }
        let client = &cx.global::<Pcg>().0;
        let tab = client.tabs.get(client.selected)?;
        let next = tab.chat.rows.last()?;
        if client.phase != Phase::Online
            || tab.history.historical
            || tab.history.is_unconfirmed()
            || !tab.chat.busy
            || !tab.chat.questions.is_empty()
            || !tab.chat.subagents.is_empty()
            || tab.history.is_loading()
            || !next.streaming
            || next.role != "assistant"
            || last.id != format!("row-{}", next.key)
            || next.text.len() <= last.content.len()
            || next.text.len() > MAX_LINE
            || !next.text.starts_with(&last.content)
        {
            return None;
        }
        let width = tr
            .reading_width
            .max_width_px()
            .map_or(held.bounds.size.width, |cap| {
                px(cap).min(held.bounds.size.width)
            });
        if !fits(&last.content, width, w) || !fits(&next.text, width, w) {
            return None;
        }
        let mut expected = Box::new(TranscriptMessage {
            id: last.id.clone(),
            role: MessageRole::Assistant,
            streaming: true,
            turn_live: true,
            timestamp: last.timestamp.clone(),
            created_at_ms: last.created_at_ms,
            content: last.content.clone(),
            ..Default::default()
        });
        if *expected != *last {
            return None;
        }
        expected.content.clone_from(&next.text);
        Some(Self {
            expected,
            count,
            wait: tr.wait.clone(),
        })
    }

    pub(super) fn unchanged(
        &self,
        ws: &Ws,
        before: &ChatLook,
        phase: Phase,
        cx: &Context<Ws>,
    ) -> bool {
        let t = &ws.workspace.transcript;
        if !quiet(ws, cx)
            || self.count != t.messages.len()
            // No elapsed clock is rendered while settling (checked on both sides).
            || self.wait != (WaitRowModel { elapsed_s: self.wait.elapsed_s, ..t.wait.clone() })
            || t.messages.changed_since(before.messages) != Some(self.count - 1)
            || t.messages.last() != Some(&*self.expected)
        {
            return false;
        }
        let mut after = ChatLook::of(ws, Some(phase));
        after.messages = before.messages;
        &after == before
    }
}

#[cfg(test)]
#[path = "offscreen_drag_tests.rs"]
mod drag_tests;
