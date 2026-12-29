//! "Branched from …" at the place a chat left its parent (`thread/fork-marker.tsx`).

use gpui::{
    Div, ElementId, InteractiveElement, ParentElement, SharedString, StatefulInteractiveElement,
    Styled, div,
};
use wings_i18n::generated::strings;
use wings_tokens::generated::font_size;
use wings_ui::Theme;
use wings_ui::scale::px;

use crate::model::{ActionHandler, TranscriptAction, TranscriptMessage, on_click_action};

/// The parent of a branched chat, on the message the line belongs to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ForkMark {
    pub parent_id: String,
    pub title: String,
    /// The line is above the message instead of below it.
    pub above: bool,
}

/// Draws `row` with the line of `msg`, if it has one.
pub(crate) fn around(
    msg: &TranscriptMessage,
    row: Div,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let Some(fork) = &msg.fork else {
        return row;
    };
    let line = line(fork, theme, handler);
    let col = div().flex().flex_col().w_full().min_w_0();
    if fork.above {
        col.child(line.mb(px(24.0))).child(row)
    } else {
        // Below the reply's hover bar.
        col.child(row).child(line.mt(px(40.0)))
    }
}

fn line(fork: &ForkMark, theme: &Theme, handler: &ActionHandler) -> Div {
    let title = match fork.title.trim() {
        "" => strings::REDESIGN_PORTAL_BRANCH_UNTITLED_CHAT,
        title => title,
    };
    let title = wings_ui::one_line(title.to_owned());
    let rule = || {
        div()
            .flex_none()
            .w(px(16.0))
            .h(px(1.0))
            .bg(theme.border_edge())
    };
    let open = TranscriptAction::OpenSession(fork.parent_id.clone());
    let link = div()
        .id(ElementId::Name("branch-fork-parent-link".into()))
        .min_w_0()
        .truncate()
        .text_color(theme.text_primary())
        .font_weight(Theme::weight_semibold())
        .cursor_pointer()
        .focusable()
        .tab_stop(true)
        .rounded(px(4.0))
        .focus_visible(|s| s.border_1().border_color(theme.border_strong()))
        .hover(|s| s.opacity(0.85))
        .aria_label(SharedString::from(format!(
            "{}{title}",
            strings::REDESIGN_PORTAL_BRANCH_BRANCHED_FROM_BEFORE
        )))
        .debug_selector(|| "branch-fork-parent-link".to_owned())
        .on_click(on_click_action(handler, open))
        .child(title);
    div()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(8.0))
        .w_full()
        .min_w_0()
        .font_family(wings_ui::faces::body())
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .text_color(theme.text_quaternary())
        .debug_selector(|| "branch-fork-marker".to_owned())
        .child(rule())
        .child(
            div()
                .flex()
                .min_w_0()
                .whitespace_nowrap()
                .child(strings::REDESIGN_PORTAL_BRANCH_BRANCHED_FROM_BEFORE)
                .child(link),
        )
        .child(rule())
}
