//! Text for a row that is one line high.
//!
//! GPUI starts a new line at every line feed, also in text set with `truncate()`, so a title a
//! person, a model or a file wrote can make its row taller. CSS folds such breaks into spaces.

use std::rc::Rc;

use gpui::{
    AnyView, App, AppContext as _, Context, Div, Empty, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, Stateful, StatefulInteractiveElement as _,
    Styled as _, StyledText, Window, div,
};

use crate::scale::{design, px};
use crate::theme::Theme;
use crate::tooltip::{TipKind, effective_delay, tooltip_surface, track_tooltip_for};

/// More than the widest window shows on one line. Shaping the rest is wasted work.
const MAX_CHARS: usize = 2_000;
/// Most text a tooltip lays out.
const TIP_MAX_CHARS: usize = 8_000;
/// Widest a tooltip gets (`max-width: 24rem`).
const TIP_MAX_WIDTH_PX: f32 = 384.0;
/// Room kept between a tooltip and the window edge (`collisionPadding`).
const TIP_WINDOW_GAP_PX: f32 = 12.0;
/// Padding and border above and below the text of a tooltip.
const TIP_FRAME_PX: f32 = 14.0;
const TIP_LINE_PX: f32 = 17.4;

fn breaks(c: char) -> bool {
    matches!(c, '\t'..='\r' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

fn cut(text: &str, max_chars: usize) -> Option<String> {
    if text.len() <= max_chars {
        return None;
    }
    let (end, _) = text.char_indices().nth(max_chars)?;
    Some(format!("{}…", &text[..end]))
}

/// The whole text with line breaks and tabs folded into single spaces. Text without any comes
/// back as it is.
pub fn folded(text: impl Into<SharedString>) -> SharedString {
    let text = text.into();
    if !text.contains(breaks) {
        return text;
    }
    let mut out = String::with_capacity(text.len());
    let parts = text.split(|c| c == ' ' || breaks(c));
    for part in parts.filter(|part| !part.is_empty()) {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(part);
    }
    out.into()
}

/// What one line shows of `text`: [`folded`], and no longer than any window is wide.
pub fn one_line(text: impl Into<SharedString>) -> SharedString {
    let text = folded(text);
    match cut(&text, MAX_CHARS) {
        Some(short) => short.into(),
        None => text,
    }
}

struct WholeText {
    text: SharedString,
    theme: Theme,
}

impl Render for WholeText {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let view = window.viewport_size();
        let room = |side| design(side) - 2.0 * TIP_WINDOW_GAP_PX;
        let lines = ((room(view.height) - TIP_FRAME_PX) / TIP_LINE_PX).max(1.0) as usize;
        tooltip_surface(self.text.clone(), &self.theme)
            .max_w(px(TIP_MAX_WIDTH_PX.min(room(view.width)).max(0.0)))
            .whitespace_normal()
            .line_clamp(lines)
            .text_ellipsis()
    }
}

/// One line of text that shows `whole` in a tooltip while the line is cut (`OverflowTip`).
///
/// Both come from [`one_line`] and [`folded`], so nothing is folded while drawing.
pub fn cut_line(
    id: impl Into<gpui::ElementId>,
    line: SharedString,
    whole: SharedString,
    theme: &Theme,
) -> Stateful<Div> {
    let id = id.into();
    let text = StyledText::new(line.clone());
    let painted = text.layout().clone();
    let theme = *theme;
    let tip_id = id.clone();
    let build = Rc::new(move |_: &mut Window, cx: &mut App| -> AnyView {
        if painted.text() == *line && line.len() >= whole.len() {
            return cx.new(|_| Empty).into();
        }
        let text = cut(&whole, TIP_MAX_CHARS).map_or_else(|| whole.clone(), Into::into);
        let tip = cx.new(|_| WholeText { text, theme }).into();
        track_tooltip_for(tip, tip_id.clone(), cx)
    });
    div()
        .id(id)
        .min_w_0()
        .truncate()
        .child(text)
        .tooltip_show_delay(effective_delay(TipKind::Hoverable))
        .tooltip(move |window, cx| build(window, cx))
}

#[cfg(test)]
#[path = "one_line_tests.rs"]
mod tests;
