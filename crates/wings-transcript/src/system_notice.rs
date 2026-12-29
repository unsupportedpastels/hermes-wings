//! Quiet system notices and expandable `BackgroundResult` disclosure rows
//! (`thread/system-message.tsx:34-81`, `thread/redesign.css:773-776`).

use gpui::{
    Div, ElementId, InteractiveElement, ParentElement, SharedString, Stateful,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, relative,
};
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, line_height_px, radius};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::scale::{chat_px, px};
use wings_ui::theme::FONT_MONO;

use crate::cards::{
    STATUS_SPINNER_PX, TOOL_DRAWER_FONT_SIZE_PX, TOOL_DRAWER_LINE_HEIGHT_PX,
    build_status_glyph_cell,
};
use crate::model::{
    ActionHandler, TranscriptAction, TranscriptMessage, TranscriptState, on_click_action,
};
use crate::scheduled_report_view::{finished_run, render_report};

/// Maximum height of an expanded system-notice detail scroll box (`320px`).
pub(crate) const NOTICE_DETAIL_MAX_HEIGHT_PX: f32 = 320.0;
const NOTICE_LINE_HEIGHT_PX: f32 = 20.0;
const NOTICE_MAX_WIDTH_PX: f32 = 704.0;
const NOTICE_ROW_GROUP: SharedString = SharedString::new_static("system-notice-row");

/// Builds the bordered block-layout scroll box containing literal monospace `detail` text.
///
/// Intentionally omits `.flex()` / `.flex_col()` so `overflow_y_scroll()` does not collapse.
pub(crate) fn build_notice_detail_box(prefix: &str, detail: &str, theme: &Theme) -> Stateful<Div> {
    let scroll_id = ElementId::Name(SharedString::from(format!("{prefix}-notice-detail")));
    div()
        .id(scroll_id)
        .w_full()
        .min_w_0()
        .mt(px(6.0))
        .max_h(px(NOTICE_DETAIL_MAX_HEIGHT_PX))
        .overflow_y_scroll()
        .restrict_scroll_to_axis()
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(radius::PORTAL_RADIUS_TILE))
        .bg(theme.card_inline())
        .border_1()
        .border_color(theme.border_hairline())
        .font_family(FONT_MONO)
        .text_size(chat_px(TOOL_DRAWER_FONT_SIZE_PX))
        .line_height(chat_px(TOOL_DRAWER_LINE_HEIGHT_PX))
        .text_color(theme.text_secondary())
        .debug_selector(|| "transcript-system-notice-detail".to_owned())
        .child(SharedString::from(detail.to_owned()))
}

/// Renders either a plain centered system notice or a compact expandable `BackgroundResult`
/// disclosure row when [`TranscriptMessage::notice_detail`] is populated.
pub(crate) fn render_system_message(
    prefix: &str,
    msg: &TranscriptMessage,
    state: &TranscriptState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    if crate::spoken_line::is_spoken_line(msg) {
        return crate::spoken_line::render(msg, theme);
    }
    if !msg.review_notes.is_empty() {
        return crate::chat_cards::render_review_notes(prefix, msg, state, theme, handler);
    }
    let selector = format!("{prefix}-system");
    let Some(detail) = msg
        .notice_detail
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    else {
        return div().flex().justify_center().w_full().min_w_0().child(
            div()
                .w(relative(0.6))
                .max_w(px(NOTICE_MAX_WIDTH_PX))
                .px(px(8.0))
                .py(px(2.0))
                .text_center()
                .text_size(chat_px(font_size::PORTAL_TYPE_META_SIZE))
                .line_height(chat_px(NOTICE_LINE_HEIGHT_PX))
                .text_color(theme.text_tertiary())
                .debug_selector(move || selector.clone())
                .child(SharedString::from(msg.content.clone())),
        );
    };

    let report = finished_run(msg);
    let detail = report.and_then(|r| r.diagnostics).unwrap_or(detail);
    let key = if msg.id.is_empty() {
        prefix
    } else {
        msg.id.as_str()
    };
    let expanded = state.is_notice_expanded(key);
    let chevron = if expanded {
        Icon::ChevronDown
    } else {
        Icon::ChevronRight
    };
    let is_process = msg.notice_kind.as_deref() == Some("process_complete");
    let toggle_id = ElementId::Name(SharedString::from(format!("{prefix}-notice-toggle")));
    let hover_bg = theme.row_hover();

    let header = div()
        .id(toggle_id)
        .group(NOTICE_ROW_GROUP)
        .flex()
        .items_center()
        .gap(px(6.0))
        .min_w_0()
        .max_w_full()
        .px(px(6.0))
        .py(px(2.0))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_mouse_down(gpui::MouseButton::Left, crate::model::stop_selection_press)
        .on_click(on_click_action(
            handler,
            TranscriptAction::ToggleNotice(key.to_owned()),
        ))
        .debug_selector(|| "transcript-system-notice-toggle".to_owned())
        .child(
            div()
                .flex_none()
                .child(icon(chevron, 12.0, theme.text_tertiary())),
        )
        .when(is_process, |row| {
            row.child(build_status_glyph_cell(icon(
                Icon::Terminal,
                STATUS_SPINNER_PX,
                theme.text_tertiary(),
            )))
        })
        .child(
            div()
                .min_w_0()
                .flex_shrink(1.0)
                .truncate()
                .text_size(chat_px(font_size::PORTAL_TYPE_META_SIZE))
                .line_height(chat_px(line_height_px::CONVERSATION_CAPTION_LINE_HEIGHT))
                .font_weight(Theme::weight_regular())
                .text_color(theme.text_secondary())
                .child(wings_ui::one_line(msg.content.clone())),
        );

    div()
        .flex()
        .flex_col()
        .items_start()
        .w_full()
        .min_w_0()
        .py(px(4.0))
        .debug_selector(move || selector.clone())
        .when_some(report, |col, r| {
            col.child(render_report(prefix, &r, msg, state, theme, handler))
        })
        .child(header)
        .when(expanded, |col| {
            col.child(build_notice_detail_box(prefix, detail, theme))
        })
}
