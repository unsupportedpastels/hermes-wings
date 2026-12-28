//! Measure one-paragraph chat rows without constructing controls, hitboxes or selection.
use super::{Viewport, WindowMetrics, begin_window_frame, take_window_plan};
use crate::{
    markdown::Block,
    markdown_render::{
        BODY_LINE_HEIGHT_PX,
        inline_flow::{InlinePlan, plan_inlines},
    },
    model::{MessageRole, ReplyToAuthor, TranscriptMessage, TranscriptState},
    selection::{BlockKind, SelectableBlock},
    view::{
        self,
        display_text::{needs_user_wrapped_text, pack_wrap_lines_tracked},
        sticky_prompt::ColumnChildMeta,
    },
};
use gpui::{Bounds, Pixels, TextStyle, TextSystem, WindowTextSystem, point, size};
use std::sync::Arc;
use wings_tokens::generated::{font_size, spacing};
use wings_ui::{
    Theme,
    scale::{chat_px, design, interface_scale, px},
};

#[cfg(test)]
#[path = "warm_layout_tests.rs"]
mod tests;

struct Measure {
    width: Pixels,
    text: WindowTextSystem,
    device: f32,
    font: Pixels,
    style: TextStyle,
}
impl Measure {
    // GPUI rounds authored lengths on the device grid, with half ties toward zero.
    fn snap(&self, v: Pixels) -> Pixels {
        px((design(v) * self.device - 0.5).ceil() / self.device)
    }
    fn prompt(&self, s: &str) -> Option<Pixels> {
        if !needs_user_wrapped_text(s) || s.contains('`') || crate::user_refs::has_reference(s) {
            return None;
        }
        let side = self.snap(px(view::USER_BUBBLE_PADDING_X)) + px(1. / interface_scale());
        // user_aligned_row gives the bubble max(380, 60%) capped to the row.
        let slot = self.width.min(
            self.snap(px(view::USER_BUBBLE_MIN_MAX_WIDTH))
                .max(self.width * 0.6),
        );
        let max_w = design(slot - side * 2.);
        let measure = |x: &str| {
            design(
                self.text
                    .layout_line(x, self.font, &[self.style.to_run(x.len())], None)
                    .width,
            )
        };
        // The alignment spacer can surrender a fraction of a pixel to flex shrink.
        // Only accept a wrap that is stable across that boundary.
        let lines_at = |w| pack_wrap_lines_tracked(s, Some(w), &measure).lines.len();
        let lines = lines_at(max_w);
        if lines != lines_at(max_w - 1.) || lines != lines_at(max_w + 1.) {
            return None;
        }
        // UserWrappedText rounds in window pixels; StyledText snaps to the device.

        let body = (chat_px(view::USER_BUBBLE_LINE_HEIGHT).round() * lines as f32)
            .max(self.snap(px(view::USER_BUBBLE_BODY_MIN_HEIGHT)))
            .min(self.snap(chat_px(view::USER_BUBBLE_CLAMP_MAX_HEIGHT)));
        let inset = self.snap(px(spacing::PORTAL_CONVERSATION_PROMPT_CLEARANCE))
            + self.snap(px(view::USER_BUBBLE_PADDING_Y))
            + px(1. / interface_scale());
        Some(body + inset * 2.)
    }
    fn reply(&self, s: &str) -> Option<Pixels> {
        let blocks = crate::markdown::notes::parse_reply(s);
        let [Block::Paragraph(items)] = &blocks[..] else {
            return None;
        };
        let (text, runs) = match plan_inlines(items, "") {
            InlinePlan::Plain(text) => {
                let run = self.style.to_run(text.len());
                (text, vec![run])
            }
            InlinePlan::Styled(r) => {
                let runs = r.build_text_runs(0..r.text.len(), &self.style.to_run(1));
                (r.text, runs)
            }
            _ => return None,
        };
        wings_ui::work::count_transcript_shape();
        let lines = self
            .text
            .shape_text(text.into(), self.font, &runs, Some(self.width), None)
            .ok()?;
        let [line] = &lines[..] else { return None };
        Some(line.size(self.snap(chat_px(BODY_LINE_HEIGHT_PX))).height)
    }
    fn height(&self, m: &TranscriptMessage) -> Option<Pixels> {
        if !is_simple_message(m) {
            return None;
        }
        match m.role {
            MessageRole::User => self.prompt(m.content.trim()),
            MessageRole::Assistant => self.reply(&m.content),
            _ => None,
        }
    }
}

fn is_simple_message(m: &TranscriptMessage) -> bool {
    if m.streaming
        || m.legacy_process_notice
        || m.facts.whole
        || m.facts.editing
        || m.facts.end != Default::default()
        || m.clock.is_some()
        || m.branch_label.is_some()
        || m.reasoning_summary.is_some()
        || m.fork.is_some()
        || m.reply_to.is_some()
        || m.error_card.is_some()
        || !m.reactions.chips.is_empty()
        || !m.tool_calls.is_empty()
        || !m.attachments.is_empty()
        || !m.changed_files.is_empty()
        || !m.review_notes.is_empty()
        || !m.saved_jobs.is_empty()
        || !m.connections.is_empty()
        || m.approval.is_some()
        || m.clarify.is_some()
        || m.notice_kind.is_some()
        || m.notice_detail.is_some()
    {
        return false;
    }
    let s = m.content.trim();
    !s.is_empty()
        && s.is_ascii()
        && m.content.len() <= 4096
        && !m.content.contains(['\n', '\r', '<', '/', '[', '@', '`'])
}
/// Verified anchor for restoring a scrolled-up reading position on warm reopen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WarmSavedAnchor {
    /// Index of the anchored assistant row in `TranscriptState::messages`.
    pub index: usize,
    /// Top of the first visible selectable block in design pixels below `view.top()`.
    pub line_y: f32,
    /// Visual body top of the anchored row in design pixels below `view.top()`.
    pub row_y: f32,
    /// Whether the row also qualifies for the plain-text opening measurer.
    pub is_simple: bool,
}

impl WindowMetrics {
    /// Returns the first visible assistant reply anchor when its selectable block and
    /// `message_tops` entry are both valid. `is_simple` is set only when the row fits the
    /// plain-text opening layout with zero offset between body top and first text block.
    pub fn warm_saved_anchor(
        state: &TranscriptState,
        view: Bounds<Pixels>,
    ) -> Option<WarmSavedAnchor> {
        if state.busy
            || state.selection.is_used()
            || state.find.open
            || state.error_banner.is_some()
            || state.active_tool_card.is_some()
            || state.prompt_ui.editing.is_some()
            || !view::sticky_prompt::is_valid_viewport(view)
        {
            return None;
        }
        let (msg_idx, msg_id, line_y, simple_block) = {
            let inner = state.selection.0.borrow();
            if !inner.sealed {
                return None;
            }
            let seen = |b: &&SelectableBlock| {
                b.author != ReplyToAuthor::User
                    && b.bounds.bottom() > view.top()
                    && b.bounds.top() < view.bottom()
            };
            let block = inner
                .blocks
                .iter()
                .filter(seen)
                .min_by(|a, b| design(a.bounds.top()).total_cmp(&design(b.bounds.top())))?;
            if block.author != ReplyToAuthor::Assistant || block.msg_id.is_empty() {
                return None;
            }
            let line_y = design(block.bounds.top() - view.top());
            if !line_y.is_finite() {
                return None;
            }
            let simple_block = block.kind == BlockKind::Flow && block.id.block_seq == 0;
            (block.msg_idx, block.msg_id.clone(), line_y, simple_block)
        };
        let msg = state.messages.get(msg_idx)?;
        if msg.role != MessageRole::Assistant
            || msg.id.as_str() != msg_id.as_ref()
            || msg.facts.editing
        {
            return None;
        }
        let row_y = state.message_tops.borrow().get(&msg.id)?;
        if !row_y.is_finite() {
            return None;
        }
        let is_simple = simple_block && is_simple_message(msg) && (row_y - line_y).abs() <= 0.05;
        Some(WarmSavedAnchor {
            index: msg_idx,
            line_y,
            row_y,
            is_simple,
        })
    }

    /// Returns `(message_index, line_y)` for the first visible single-block assistant
    /// reply when its selectable block matches `message_tops` and its row fits the
    /// simple opening layout. `line_y` is in design pixels below `view.top()`.
    pub fn warm_reading_anchor(
        state: &TranscriptState,
        view: Bounds<Pixels>,
    ) -> Option<(usize, f32)> {
        let anchor = Self::warm_saved_anchor(state, view)?;
        anchor.is_simple.then_some((anchor.index, anchor.line_y))
    }
    /// Seed only fresh, uncomplicated text histories. Measure the current projection,
    /// not a closed tab: most rows brought in by prepends may still be estimates.
    /// If any slot needs a widget, leave the ordinary first layout intact.
    pub fn measure_opening(
        &self,
        state: &TranscriptState,
        bounds: Bounds<Pixels>,
        backing: f32,
        text: Arc<TextSystem>,
    ) {
        let count = state.messages.len();
        if !(128..=4096).contains(&count)
            || !self.is_empty()
            || state.busy
            || state.selection.is_used()
            || state.find.open
            || state.error_banner.is_some()
            || state.active_tool_card.is_some()
            || !view::sticky_prompt::is_valid_viewport(bounds)
            || !matches!(backing, 1. | 2.)
            || state
                .messages
                .iter()
                .map(|m| m.content.len())
                .sum::<usize>()
                > 1024 * 1024
        {
            return;
        }
        let shared = crate::row_facts::of(&state.messages);
        let facts = shared.borrow();
        if !facts.runs.is_empty() {
            return;
        }
        let mut m = Measure {
            width: bounds.size.width,
            text: WindowTextSystem::new(text.clone()),
            device: backing * interface_scale(),
            font: chat_px(font_size::PORTAL_TYPE_BODY_SIZE),
            style: TextStyle {
                font_family: wings_ui::faces::body(),
                font_weight: Theme::weight_regular(),
                ..Default::default()
            },
        };
        m.width -= m.snap(px(spacing::PORTAL_COLUMN_CONVERSATION_GUTTER)) * 2.;
        if let Some(max) = state.reading_width.max_width_px() {
            m.width = m.width.min(m.snap(px(max)));
        }
        m.width -= m.snap(px(if state.prompt_ui.narrow {
            spacing::PORTAL_SPACE_COMPACT
        } else {
            spacing::PORTAL_COMPOSER_INSET
        })) * 2.;
        if m.width < px(200.) {
            return;
        }
        let mut y = px(0.);
        let mut children = Vec::with_capacity(count);
        let mut metas = Vec::with_capacity(count);
        for (i, msg) in state.messages.iter().enumerate() {
            // Bound shaped lines independently of the number of loaded pages. Do not
            // put these measurements into the window's paint cache.
            if i > 0 && i % 64 == 0 {
                m.text = WindowTextSystem::new(text.clone());
            }
            let Some(h) = m.height(msg) else { return };
            y += m.snap(px(facts.tops[i]));
            children.push(Bounds::new(point(px(0.), y), size(m.width, h)));
            metas.push(ColumnChildMeta::plain(facts.weights[i]));
            y += h;
        }
        drop(facts);
        // Use the regular recorder so body offsets, pins and fingerprints agree
        // with a full layout. Only the real paint publishes positions to the UI.
        let vp = Viewport {
            size: bounds.size,
            anchor: None,
        };
        let (_, _guard, _) = begin_window_frame(self, state, vp);
        if let (Some(plan), _) = take_window_plan(false) {
            plan.record_prepaint(&children, &metas, None, None, bounds, None);
        }
    }
}
