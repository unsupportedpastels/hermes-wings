//! Transcript cards: tool-call rows, reasoning summaries, approval prompts,
//! clarify-question cards, attachment strips, and the welcome/empty state.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, LazyLock};
use wings_ui::scale::{chat_px, px};

use gpui::{
    App, Div, ElementId, FontFeatures, InteractiveElement, IntoElement, ParentElement,
    SharedString, Stateful, StatefulInteractiveElement, Styled, Svg, Window, div,
    prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::colors::CONVERSATION_SCAFFOLD_META;
use wings_tokens::generated::{font_size, letter_spacing_px, line_height_px, radius, spacing};
use wings_ui::Theme;
use wings_ui::controls::{BadgeStyle, BadgeTone, badge};
use wings_ui::icon::{icon, spinner};
use wings_ui::plugin_marks::PluginMark;

use crate::model::{
    ActionHandler, AttachmentImage, ClarifyCardModel, MessageAttachment, ToolCallItem,
    ToolCallStatus, TranscriptAction, TranscriptMessage, TranscriptState, on_click_action,
};
use crate::selection::TranscriptSelection;
use crate::turn_layout::{is_open_edit, stands_alone};
use crate::view::display_text::render_tracked_display_text;
use crate::view::wait_anim::{resolve_tool_icon, scaffold_caret, scaffold_toggle_header};

#[path = "error_card.rs"]
mod error_card;
#[path = "reasoning_card.rs"]
pub(crate) mod reasoning_card;
#[path = "system_notice.rs"]
mod system_notice;
#[path = "tool_cards_view.rs"]
mod tool_cards_view;
#[path = "tool_drawer.rs"]
mod tool_drawer;
pub(crate) use tool_drawer::{visit_drawer_search_text, visit_open_drawer};
#[path = "tool_row_face.rs"]
mod tool_row_face;

pub use crate::approval_card::render_approval_card;
pub use crate::turn_layout::is_file_edit as is_file_edit_tool;
pub use error_card::safe_billing_url;
pub(crate) use reasoning_card::ReasoningCardSpec;
#[cfg(test)]
pub(crate) use system_notice::build_notice_detail_box;
pub use tool_cards_view::render_interactive_tool_card;
#[cfg(test)]
pub(crate) use tool_drawer::build_tool_drawer_body;
pub use tool_drawer::{
    ToolDrawerPrefs, count_diff_lines, set_tool_drawer_prefs, tool_copy_payload, tool_drawer_prefs,
};
#[cfg(test)]
pub(crate) use tool_row_face::tool_title_color;

/// Fixed `1rem` (`16px`) status glyph cell (`thread/redesign.css:1453-1456, 1595-1603`).
pub(crate) const STATUS_GLYPH_CELL_PX: f32 = spacing::PORTAL_ICON_SIZE;
/// Transcript spinner size (`0.875rem` / `14px`, `redesign.css:1605-1611`, `tool/fallback.tsx:232`).
pub(crate) const STATUS_SPINNER_PX: f32 = 14.0;
/// Wait-row minimum height (`1.5rem` / `24px`, `thread/redesign.css:1562`).
pub(crate) const WAIT_ROW_MIN_HEIGHT_PX: f32 = 24.0;
/// Wait-row label line height (`1.05rem` / `16.8px`, `thread/redesign.css:10`).
pub(crate) const WAIT_LABEL_LINE_HEIGHT_PX: f32 = line_height_px::CONVERSATION_LINE_HEIGHT;
/// Gap between top-level blocks of one reply (`1.25rem` / `20px`, `thread/redesign.css:22`).
pub(crate) const PORTAL_TURN_BLOCK_GAP_PX: f32 = 20.0;
/// Expanded tool header inner min-height (`py-1.5` `12px` + `1.05rem` `16.8px`, `tool/fallback.tsx:745`).
pub(crate) const TOOL_HEADER_EXPANDED_MIN_HEIGHT_PX: f32 = 12.0 + WAIT_LABEL_LINE_HEIGHT_PX;
/// Collapsed tool header min-height (`1rem` / `16px`, `thread/redesign.css:1436-1438`).
pub(crate) const TOOL_HEADER_COLLAPSED_MIN_HEIGHT_PX: f32 =
    line_height_px::CONVERSATION_CAPTION_LINE_HEIGHT;
/// Padding of the open drawer, and the gap between its sections (`p-1.5 gap-1.5`, `tool/fallback.tsx:984`).
pub(crate) const TOOL_DRAWER_PAD_PX: f32 = 6.0;
/// Expanded tool drawer monospace font size (`0.7rem` / `11.2px`, `tool/fallback.tsx:136`).
pub(crate) const TOOL_DRAWER_FONT_SIZE_PX: f32 = 11.2;
/// Expanded tool drawer monospace line height (`0.7rem * 1.625` / `18.2px`, `tool/fallback.tsx:136`).
pub(crate) const TOOL_DRAWER_LINE_HEIGHT_PX: f32 = 18.2;
/// Corner of an open card outside a run of steps (`rounded-[0.3125rem]`, `tool/fallback.tsx:134`).
const STANDALONE_RADIUS_PX: f32 = 5.0;
/// Trailing tool-row count badge font size (`0.625rem` / `10px`, `scaffold-row.tsx:24-25`).
pub(crate) const TOOL_COUNT_LABEL_FONT_SIZE_PX: f32 = 10.0;
/// Resting opacity of `[data-conversation-scaffold]` tool rows (`styles.css:2530-2548`).
pub(crate) const SCAFFOLD_REST_OPACITY: f32 = 0.67;

fn tabular_nums() -> FontFeatures {
    static FEATURES: LazyLock<Arc<Vec<(String, u32)>>> =
        LazyLock::new(|| Arc::new(vec![("tnum".to_owned(), 1)]));
    FontFeatures(Arc::clone(&FEATURES))
}
/// Trimmed count badge shown on settled tool rows (`fallback-model/index.ts:1563`, `fallback.tsx:785`).
pub(crate) fn tool_header_count_label(item: &ToolCallItem) -> Option<&str> {
    (item.status == ToolCallStatus::Done)
        .then_some(item.count_label.as_deref()?.trim())
        .filter(|s| !s.is_empty())
}
/// Trailing count badge (`SCAFFOLD_META_CLASS`, `scaffold-row.tsx:24-25`, `fallback.tsx:785`).
pub(crate) fn build_tool_count_label(label: &str, theme: &Theme) -> Div {
    let fg = theme.token_color("conversation-scaffold-meta", CONVERSATION_SCAFFOLD_META);
    div()
        .flex_none()
        .whitespace_nowrap()
        .text_size(chat_px(TOOL_COUNT_LABEL_FONT_SIZE_PX))
        .line_height(chat_px(line_height_px::CONVERSATION_CAPTION_LINE_HEIGHT))
        .font_weight(Theme::weight_regular())
        .font_features(tabular_nums())
        .text_color(fg)
        .debug_selector(|| "transcript-tool-count".to_owned())
        .child(SharedString::from(label.to_owned()))
}
/// Returns `(min_height, pad_x, pad_y)` for a tool row header (`tool/fallback.tsx:745`,
/// `thread/redesign.css:10, 1436-1438`).
pub(crate) const fn tool_header_metrics(expanded: bool) -> (f32, f32, f32) {
    if expanded {
        (TOOL_HEADER_EXPANDED_MIN_HEIGHT_PX, 8.0, 6.0)
    } else {
        (TOOL_HEADER_COLLAPSED_MIN_HEIGHT_PX, 0.0, 0.0)
    }
}

/// Gap between sibling sections inside one assistant message (`styles.css:2652-2675`):
/// `4px` for pure scaffolding (reasoning/tool blocks), `20px` otherwise.
pub(crate) fn assistant_column_gap(msg: &TranscriptMessage, has_blocks: bool) -> f32 {
    if !has_blocks
        && msg.attachments.is_empty()
        && msg.approval.is_none()
        && msg.clarify.is_none()
        && msg.error_card.is_none()
    {
        spacing::SCAFFOLD_BLOCK_GAP
    } else {
        PORTAL_TURN_BLOCK_GAP_PX
    }
}
/// Centers a status glyph inside a `16px` cell so status transitions do not shift labels.
pub(crate) fn build_status_glyph_cell(child: impl IntoElement) -> Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(STATUS_GLYPH_CELL_PX))
        .child(child)
}
/// Running tool spinner (`14px`, `--ui-text-tertiary`, `tool/fallback.tsx:227-236`).
pub(crate) fn build_tool_running_spinner(theme: &Theme) -> Svg {
    spinner(STATUS_SPINNER_PX, theme.text_tertiary())
}
/// Maps a `wings_protocol::tool_title::tool_icon_key` slug or raw tool name to a Portal [`Icon`].
pub fn tool_icon(key: Option<&str>) -> Icon {
    key.and_then(resolve_tool_icon).unwrap_or(Icon::Terminal)
}
/// Static hover-group identifier for tool-call headers (`GroupHitboxes` safe).
const TOOL_ROW_GROUP: SharedString = SharedString::new_static("tool-row");
/// Renders a compact collapsible tool-call card.
pub fn render_tool_card(
    item: &ToolCallItem,
    theme: &Theme,
    on_action: impl Fn(TranscriptAction, &mut Window, &mut App) + 'static,
) -> Div {
    let handler: ActionHandler = Rc::new(on_action);
    render_tool_card_with_handler(item, &HashMap::new(), theme, &handler)
}
/// "Your computer" on a call that acts on this computer, from its start on.
fn device_badge(theme: &Theme) -> Stateful<Div> {
    let tip = *theme;
    badge(
        strings::ASSISTANT_APPROVAL_DEVICE_BADGE,
        BadgeTone::Neutral,
        BadgeStyle::Outline,
        theme,
    )
    .id("transcript-tool-device-badge")
    .debug_selector(|| "transcript-tool-device-badge".to_owned())
    .tooltip(move |_, cx| {
        let hint = strings::ASSISTANT_APPROVAL_DEVICE_BADGE_HINT;
        crate::message_actions::action_tooltip_view(hint, tip, cx)
    })
}

pub(crate) fn render_tool_card_with_handler(
    item: &ToolCallItem,
    images: &HashMap<String, AttachmentImage>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    render_tool_card_with_slots(item, images, None, theme, handler)
}

pub(crate) fn render_tool_card_with_slots(
    item: &ToolCallItem,
    images: &HashMap<String, AttachmentImage>,
    progress_slots: Option<&HashMap<String, gpui::Entity<crate::model::ToolProgressLabel>>>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let prefs = tool_drawer_prefs();
    let summary_only = prefs.summary_only(item);
    let expanded = item.expanded && !summary_only;
    let toggle_id = ElementId::Name(SharedString::from(format!("tool-toggle-{}", item.id)));
    let group_name = TOOL_ROW_GROUP;
    let can_open = !summary_only && tool_drawer::has_drawer(item);
    let (row_min_h, row_px, row_py) = tool_header_metrics(expanded);
    // Only a run of steps uses the tighter 16px line (`thread/redesign.css:1433-1441`).
    let row_min_h = if stands_alone(&item.name) {
        row_min_h.max(WAIT_LABEL_LINE_HEIGHT_PX)
    } else {
        row_min_h
    };
    let header = scaffold_toggle_header(
        toggle_id,
        group_name.clone(),
        expanded,
        row_min_h,
        row_px,
        row_py,
        theme,
    )
    .debug_selector(|| format!("tool-row-{}", item.id))
    .map(|row| {
        if !can_open {
            return row.cursor_default();
        }
        row.on_click(on_click_action(
            handler,
            TranscriptAction::ToggleTool(item.id.clone()),
        ))
    })
    // tool/fallback.tsx:227-300 & redesign.css:1449-1456: a 14px glyph in a 16px cell. A tool
    // without an icon keeps no empty cell, so its title starts flush.
    .children(tool_row_face::build_glyph(item, theme))
    .child(tool_row_face::build_title(item, theme))
    .when_some(item.outcome_label.as_deref(), |row, label| {
        row.child(build_tool_count_label(label, theme))
    })
    .when_some(tool_header_count_label(item), |row, count| {
        row.child(build_tool_count_label(count, theme))
    })
    .when_some(tool_drawer::diff_stats(item), |row, stats| {
        row.child(tool_drawer::build_diff_stats(stats, theme))
    })
    .when_some(
        item.duration_label.as_deref().filter(|s| {
            !s.trim().is_empty()
                && item.status != ToolCallStatus::Running
                // An edited file shows its counts, never how long it took (fallback.tsx:811).
                && !is_file_edit_tool(&item.name)
        }),
        |row, dur| {
            row.child(
                build_tool_count_label(dur, theme)
                    .when(tool_row_face::is_landed_memory(item), |el| {
                        el.text_color(tool_row_face::memory_meta_ink(theme))
                    })
                    .debug_selector(|| "transcript-tool-duration".to_owned()),
            )
        },
    )
    .when(item.local_device, |row| row.child(device_badge(theme)))
    .when(can_open, |row| {
        row.child(scaffold_caret(group_name.clone(), expanded, 0.0, theme))
    })
    // fallback.tsx:402-418: live MCP progress (`42% · message`) sits right before the running timer.
    .when(item.status == ToolCallStatus::Running, |row| {
        if let Some(slot) = progress_slots.and_then(|m| m.get(&item.id)) {
            row.child(slot.clone())
        } else if let Some(text) = item.progress.as_deref().filter(|s| !s.is_empty()) {
            row.child(crate::tool_item::render_progress_label(
                &item.id, text, theme,
            ))
        } else {
            row
        }
    })
    // fallback.tsx:699-706: only a call still running keeps a clock, after the caret.
    .when_some(
        item.running_secs
            .filter(|_| item.status == ToolCallStatus::Running),
        |row, secs| {
            row.child(build_tool_count_label(
                &crate::wait_status::format_elapsed(secs),
                theme,
            ))
        },
    )
    .when(item.status != ToolCallStatus::Running, |row| {
        row.child(tool_drawer::build_dismiss_button(
            item, group_name, expanded, theme, handler,
        ))
    });
    let alone = stands_alone(&item.name);
    let mut container = div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .when(!expanded, |el| {
            el.items_start().rounded(px(radius::PORTAL_RADIUS_SURFACE))
        })
        // Every row rests dimmed, open or not, except an open diff (`styles.css:2577-2654`).
        .when(!is_open_edit(item), |el| {
            el.opacity(SCAFFOLD_REST_OPACITY).hover(|s| s.opacity(1.0))
        })
        .when(expanded, |el| {
            el.border_1()
                .border_color(theme.border_hairline())
                .rounded(px(if alone {
                    STANDALONE_RADIUS_PX
                } else {
                    radius::PORTAL_RADIUS_TILE
                }))
                .when(!alone, |el| el.bg(theme.card()))
        })
        .overflow_hidden()
        .debug_selector(|| "transcript-tool-card".to_owned())
        .child(header);
    // Preserve `-> Div` for public callers while persisting GPUI hover state.
    container.interactivity().element_id = Some(ElementId::Name(SharedString::from(format!(
        "tool-card-{}",
        item.id
    ))));
    if expanded {
        let body =
            tool_drawer::build_tool_drawer_body_with_images(item, images, prefs, theme, handler);
        container = container.child(tool_drawer::with_copy_button(body, item, theme, handler));
    }
    container
}
/// Renders a collapsible reasoning/thinking summary row (`Thought` / `Thought for Xs`).
pub fn render_reasoning_card(
    message_id: &str,
    label: Option<&str>,
    summary: &str,
    expanded: bool,
    streaming: bool,
    theme: &Theme,
    on_action: impl Fn(TranscriptAction, &mut Window, &mut App) + 'static,
) -> Div {
    let handler: ActionHandler = Rc::new(on_action);
    let spec = ReasoningCardSpec {
        message_id,
        label,
        summary,
        expanded,
        streaming,
        duration_ms: None,
    };
    render_reasoning_card_with_handler(&spec, &TranscriptState::default(), theme, &handler)
}
pub(crate) fn render_reasoning_card_with_handler(
    spec: &ReasoningCardSpec<'_>,
    state: &TranscriptState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    reasoning_card::render_reasoning_card_with_state(spec, state, theme, handler)
}
/// Renders an inline structured clarify-question card with prompt and option buttons.
pub fn render_clarify_card(
    model: &ClarifyCardModel,
    theme: &Theme,
    on_action: impl Fn(TranscriptAction, &mut Window, &mut App) + 'static,
) -> Div {
    let handler: ActionHandler = Rc::new(on_action);
    render_clarify_card_with_handler(model, None, theme, &handler)
}
pub(crate) use crate::widgets::render_clarify_card_with_handler;
/// Renders the top-level transcript error banner constrained to `max_width`.
pub(crate) fn render_error_banner(message: &str, max_width: f32, theme: &Theme) -> Div {
    div()
        .flex_none()
        .w_full()
        .max_w(px(max_width))
        .mx_auto()
        .mt(px(12.0))
        .px(px(spacing::PORTAL_COLUMN_CONVERSATION_GUTTER))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .w_full()
                .px(px(12.0))
                .py(px(8.0))
                .rounded(px(radius::PORTAL_RADIUS_CARD))
                .bg(theme.badge_error_fill())
                .border_1()
                .border_color(theme.border_danger())
                .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
                .line_height(px(error_card::ERROR_LINE_HEIGHT_PX))
                .text_color(theme.badge_error_ink())
                .debug_selector(|| "transcript-error-banner".to_owned())
                .child(icon(Icon::Error, 14.0, theme.badge_error_ink()))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(SharedString::from(message.to_owned())),
                ),
        )
}
/// Wait-row spinner (`14px`, `--portal-text-brand`, `redesign.css:1605-1611`).
pub(crate) fn build_wait_spinner(theme: &Theme) -> Svg {
    spinner(STATUS_SPINNER_PX, theme.text_brand())
}
/// Wait-row label (`12px` / `16.8px`, regular weight `500`, `scaffold-row.tsx:19-20`).
pub(crate) fn build_wait_label(text: impl Into<SharedString>, theme: &Theme) -> Div {
    div()
        .min_w_0()
        .truncate()
        .text_size(chat_px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(chat_px(WAIT_LABEL_LINE_HEIGHT_PX))
        .font_weight(Theme::weight_regular())
        .text_color(theme.text_primary())
        .child(text.into())
}
/// Renders a centered quiet system notice row (`thread/redesign.css:773-776`) or an
/// expandable `BackgroundResult` disclosure row when [`TranscriptMessage::notice_detail`] is set.
pub(crate) fn render_system_message(
    prefix: &str,
    msg: &TranscriptMessage,
    state: &TranscriptState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    system_notice::render_system_message(prefix, msg, state, theme, handler)
}
/// Renders a wrapping strip of clickable message attachment chips.
pub(crate) fn render_attachments_strip(
    id_prefix: &str,
    attachments: &[MessageAttachment],
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let hover_bg = theme.control_hover();
    let mut strip = div()
        .flex()
        .flex_wrap()
        .items_center()
        .min_w_0()
        .gap(px(6.0))
        .debug_selector(|| "transcript-attachments".to_owned());
    for (idx, att) in attachments.iter().enumerate() {
        if !att.is_image {
            strip = strip.child(crate::view::attachment_thumb::render_file_attachment_card(
                id_prefix, idx, att, theme, handler,
            ));
            continue;
        }
        let chip_id = ElementId::Name(SharedString::from(format!("{id_prefix}-att{idx}")));
        strip = strip.child(
            div()
                .id(chip_id)
                .flex_none()
                .flex()
                .items_center()
                .gap(px(6.0))
                .max_w(px(240.0))
                .px(px(8.0))
                .py(px(4.0))
                .rounded(px(radius::PORTAL_RADIUS_SURFACE))
                .bg(theme.card_inline())
                .border_1()
                .border_color(theme.border_hairline())
                .text_size(chat_px(font_size::PORTAL_TYPE_META_SIZE))
                .text_color(theme.text_primary())
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_mouse_down(gpui::MouseButton::Left, crate::model::stop_selection_press)
                .on_click(on_click_action(
                    handler,
                    TranscriptAction::OpenAttachment(att.id.clone()),
                ))
                .child(icon(Icon::Image, 13.0, theme.text_secondary()))
                .child(
                    div()
                        .min_w_0()
                        .flex_shrink(1.0)
                        .truncate()
                        .child(wings_ui::one_line(att.label.clone())),
                )
                .when_some(
                    att.badge.as_ref().filter(|s| !s.trim().is_empty()),
                    |el, b| {
                        el.child(badge(
                            b.clone(),
                            BadgeTone::Neutral,
                            BadgeStyle::FormatTag,
                            theme,
                        ))
                    },
                ),
        );
    }
    strip
}
/// Renders the Portal empty-chat landing greeting matching `519585b`
/// `discovery/starter-ideas.tsx` and `discovery/first-time-copy.ts:207, 213`.
pub fn render_welcome(
    agent_name: &str,
    starter_prompts: &[String],
    theme: &Theme,
    on_action: impl Fn(TranscriptAction, &mut Window, &mut App) + 'static,
) -> Div {
    let handler: ActionHandler = Rc::new(on_action);
    render_welcome_with_handler(agent_name, starter_prompts, theme, &handler)
}
pub(crate) fn render_welcome_with_handler(
    _agent_name: &str,
    _starter_prompts: &[String],
    theme: &Theme,
    _handler: &ActionHandler,
) -> Div {
    render_landing_greeting(theme, None)
}
/// Renders the landing greeting, letting text effects reach its title when `effects` is set.
pub fn render_landing_greeting(theme: &Theme, effects: Option<&TranscriptSelection>) -> Div {
    let text = strings::REDESIGN_FIRST_TIME_LANDING_TITLE;
    let subtitle = strings::REDESIGN_FIRST_TIME_LANDING_SUBTITLE_RETIRED;
    let title = render_tracked_display_text(text, letter_spacing_px::PORTAL_TRACKING_DISPLAY);
    let title = match effects {
        Some(state) => crate::text_effect::effect_title(text, title, state),
        None => title.into_any_element(),
    };
    greeting(title, subtitle, theme)
}
/// The greeting a plugin gives an empty chat it owns.
pub(crate) fn render_plugin_greeting(mark: &PluginMark, theme: &Theme) -> Div {
    let title = div().child(mark.text.clone()).into_any_element();
    greeting(title, &mark.detail, theme).debug_selector(|| "plugin-chat-empty".to_owned())
}
fn greeting(title: gpui::AnyElement, subtitle: &str, theme: &Theme) -> Div {
    // 28e866ada7 discovery.css:156-163,988-992, type.css:42,88,100: Oswald 40/44, -1px tracking.
    div()
        .flex_1()
        .min_h_full()
        .flex()
        .flex_col()
        .items_start()
        .justify_center()
        .w_full()
        .min_w_0()
        .max_w(px(spacing::PORTAL_COLUMN_LANDING))
        .mx_auto()
        // stage.css:65: landing group centers at `calc(50% - 0.9375rem)` (`-15px` offset).
        .pb(px(30.0))
        .gap(px(8.0))
        .debug_selector(|| "transcript-welcome".to_owned())
        .child(
            div()
                .w_full()
                .min_w_0()
                .font_family(wings_ui::faces::display())
                .text_size(px(font_size::PORTAL_TYPE_DISPLAY_XL_SIZE))
                .line_height(px(44.0))
                .font_weight(Theme::weight_display())
                .text_color(theme.text_primary())
                .child(title),
        )
        .child(
            div()
                .min_w_0()
                .text_size(px(font_size::PORTAL_TYPE_BODY_SIZE))
                .line_height(px(21.0))
                .font_weight(Theme::weight_regular())
                .text_color(theme.text_secondary())
                .child(subtitle.to_owned()),
        )
}
/// Appends the pending approval stack below the assistant message footer (`thread/list.tsx:1974`).
pub(crate) fn append_approval_stack(
    row: Div,
    idx: usize,
    msg: &TranscriptMessage,
    reserve_footer: bool,
    state: &TranscriptState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    if let Some(approval) = &msg.approval {
        let summary = crate::approval_card::activity_summary(&state.messages);
        let stack = crate::selection::with_message_scope(
            idx,
            &msg.id,
            crate::model::ReplyToAuthor::Assistant,
            false,
            false,
            || {
                crate::approval_card::render_approval_stack(
                    approval,
                    &state.approval_ui,
                    summary.as_deref(),
                    theme,
                    handler,
                )
            },
        );
        let stack = if reserve_footer {
            stack.mt(px(crate::message_actions::ASSISTANT_ACTION_BAR_HEIGHT_PX))
        } else {
            stack
        };
        return gpui::div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .child(row)
            .child(stack);
    }
    row
}
/// Appends any inline clarify and structured error cards to an assistant column.
pub(crate) fn append_inline_cards(
    mut col: Div,
    _idx: usize,
    scope: &str,
    msg: &TranscriptMessage,
    state: &TranscriptState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    if let Some(clarify) = &msg.clarify {
        let sel = state
            .clarify_selections
            .get(&clarify.id)
            .map(String::as_str);
        col = col.child(
            crate::clarify_slot::render_card(clarify, sel, state, theme, handler)
                .on_mouse_down(gpui::MouseButton::Left, crate::model::stop_selection_press),
        );
    }
    if let Some(item) = &msg.error_card {
        col = col.child(
            error_card::render_error_card_with_handler(scope, msg, item, state, theme, handler)
                .on_mouse_down(gpui::MouseButton::Left, crate::model::stop_selection_press),
        );
    }
    crate::chat_cards::append(col, msg, state, theme, handler)
}
/// Appends the active protocol-backed interactive tool card below the transcript body when set.
pub(crate) fn append_active_tool_card(
    root: Div,
    state: &TranscriptState,
    max_width: f32,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    match &state.active_tool_card {
        Some(active) => root.child(tool_cards_view::render_active_tool_card_slot(
            active,
            &state.connection_ui,
            max_width,
            theme,
            handler,
        )),
        None => root,
    }
}
#[cfg(test)]
#[path = "error_card_tests.rs"]
mod error_card_tests;
#[cfg(test)]
#[path = "cards_look_tests.rs"]
mod look_tests;
