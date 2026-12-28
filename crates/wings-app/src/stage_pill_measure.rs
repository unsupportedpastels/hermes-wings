//! Text-width measurement and scroll-state gating for [`super::attach_stage_pill`].

use super::{
    CHIP_CHROME_X_PX, CHIP_MAX_WIDTH_PX, STAGE_PILL_BOUNDS_MAX_BYTES, STAGE_PILL_SCROLL_EPS_PX,
    USER_BUBBLE_CHROME_X_PX, Ws, ne,
};
use gpui::{FontWeight, SharedString, TextRun, Window, font};
use wings_tokens::generated::font_size;
use wings_transcript::model::MessageRole;
use wings_ui::Theme;
use wings_ui::scale::{chat, design, px};

/// Returns `true` when the clamped scroll offset lies past `-STAGE_PILL_SCROLL_EPS_PX`
/// (or when either input is non-finite).
pub(crate) fn stage_pill_offset_is_scrolled(offset_y: f32, max_y: f32) -> bool {
    !offset_y.is_finite()
        || !max_y.is_finite()
        || offset_y.clamp(-max_y.max(0.0), 0.0) < -STAGE_PILL_SCROLL_EPS_PX
}

/// Returns `true` when transcript scroll state precludes trusting the top user bubble
/// to remain beside the floating stage pill.
///
/// Clamps `offset_y` against `[-max_y.max(0.0), 0.0]` so transient wheel overscroll
/// on non-scrollable chats does not force clearance, while preserving `pending_bottom`,
/// `scroll_to_bottom`, and `scroll_top` for frame 0 before `max_offset` is measured.
pub(super) fn stage_pill_transcript_scrolled(
    offset_y: f32,
    max_y: f32,
    pending_bottom: bool,
    scroll_to_bottom: bool,
    scroll_top: Option<f32>,
) -> bool {
    let eps = STAGE_PILL_SCROLL_EPS_PX;
    stage_pill_offset_is_scrolled(offset_y, max_y)
        || pending_bottom
        || scroll_to_bottom
        || scroll_top.is_some_and(|y| !y.is_finite() || y > eps)
}

fn measure_line_width(text: &str, sz: f32, weight: FontWeight, win: &Window) -> Option<f32> {
    let mut face = font(wings_ui::faces::body());
    face.weight = weight;
    let run = TextRun {
        len: text.len(),
        font: face,
        ..TextRun::default()
    };
    let line =
        win.text_system()
            .layout_line(SharedString::from(text.to_owned()), px(sz), &[run], None);
    let w = design(line.width);
    (w.is_finite() && w > 0.0).then_some(w)
}

pub(super) fn measure_stage_pill_width(title: &str, win: &Window) -> Option<f32> {
    let bad = title.is_empty()
        || title.len() > STAGE_PILL_BOUNDS_MAX_BYTES
        || title.chars().any(char::is_control);
    let fs = font_size::PORTAL_TYPE_COMPOSER_SIZE;
    let w = (!bad).then(|| measure_line_width(title, fs, Theme::weight_semibold(), win))??;
    Some((CHIP_CHROME_X_PX + w.ceil()).min(CHIP_MAX_WIDTH_PX))
}

pub(super) fn measure_first_user_bubble_width(ws: &Ws, win: &Window) -> Option<f32> {
    let w = &ws.workspace;
    let off = design(ws.transcript_scroll.offset().y);
    let max_y = design(ws.transcript_scroll.max_offset().y);
    let scrolled = stage_pill_transcript_scrolled(
        off,
        max_y,
        ws.transcript_follow.is_pending_bottom(),
        w.scroll_to_bottom,
        w.scroll_top,
    );
    let has_err = w.transcript.error_banner.as_deref().and_then(ne).is_some();
    let msg = (!scrolled && !has_err).then(|| w.transcript.messages.first())??;
    let plain = msg.role == MessageRole::User
        && !msg.streaming
        && msg.attachments.is_empty()
        && msg.branch_label.is_none();
    let text = plain.then(|| ne(&msg.content))??;
    if text.len() > STAGE_PILL_BOUNDS_MAX_BYTES
        || text.contains('`')
        || text
            .chars()
            .any(|c| c.is_control() && c != '\n' && c != '\r')
    {
        return None;
    }
    let (fs, wt) = (
        chat(font_size::PORTAL_TYPE_BODY_SIZE),
        Theme::weight_regular(),
    );
    let mut widest = 0.0_f32;
    for line in text
        .split('\n')
        .map(|r| r.strip_suffix('\r').unwrap_or(r))
        .filter(|l| !l.is_empty())
    {
        widest = widest.max(measure_line_width(line, fs, wt, win)?);
    }
    (widest > 0.0).then_some(USER_BUBBLE_CHROME_X_PX + widest.ceil())
}
