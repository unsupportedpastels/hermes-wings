//! What was said in a live call beside the messages: the voice's own words, and what the user said to
//! it (`thread/voice-spoken-lines.tsx`). Quiet rows that belong to no turn.

use gpui::{Div, InteractiveElement, ParentElement, SharedString, Styled, div};
use wings_i18n::generated::strings as s;
use wings_icons::generated::Icon;
use wings_tokens::generated::font_size;
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::scale::{chat_px, px};

use crate::model::TranscriptMessage;

/// `notice_kind` of a line the user said, and of one the voice said.
pub const USER: &str = "voice-line-user";
pub const VOICE: &str = "voice-line-voice";

/// `--portal-conversation-meta-line`.
const LINE_PX: f32 = 16.0;
/// The space between "You said:" and the words.
const LABEL_GAP_PX: f32 = 3.0;

pub(crate) fn is_spoken_line(msg: &TranscriptMessage) -> bool {
    matches!(msg.notice_kind.as_deref(), Some(USER | VOICE))
}

pub(crate) fn render(msg: &TranscriptMessage, theme: &Theme) -> Div {
    let user = msg.notice_kind.as_deref() == Some(USER);
    let glyph = if user { Icon::Mic } else { Icon::AudioWaveform };
    let words = div()
        .flex_1()
        .min_w_0()
        .italic()
        .child(SharedString::from(msg.content.clone()));
    let label = user.then(|| div().flex_none().child(s::ASSISTANT_THREAD_YOU_SAID));
    div()
        .flex()
        .items_start()
        .gap(px(6.0))
        .w_full()
        .min_w_0()
        .text_size(chat_px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(chat_px(LINE_PX))
        .text_color(theme.text_secondary())
        .opacity(0.67)
        .hover(|el| el.opacity(1.0))
        .debug_selector(move || {
            let who = if user { "user" } else { "voice" };
            format!("voice-spoken-line-{who}")
        })
        .child(
            div()
                .flex_none()
                .h(chat_px(LINE_PX))
                .flex()
                .items_center()
                .child(icon(glyph, 12.0, theme.text_tertiary())),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .gap(chat_px(LABEL_GAP_PX))
                .children(label)
                .child(words),
        )
}
