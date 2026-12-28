//! Hover action bars (`Branch in new chat` / `Copy` for assistant, `Copy` for user)
//! on settled messages, matching `519585b` `thread/assistant-message.tsx:1474-1493`,
//! `thread/redesign.css:503-506, 1531-1544`, `styles.css:2688-2772`, and
//! `app/redesign/portal-floating.css:430-435`.
//!
//! Geometry fits inside the existing turn gaps (`30px` `aui_msg-actions`) using a matching
//! negative bottom margin, and [`RevealBar`] keeps it hidden and unclickable at rest, so
//! resting transcript layout, pixels, and unhovered hit targets never shift.

use std::sync::OnceLock;

use gpui::{
    App, ClickEvent, Div, ElementId, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, Stateful, StatefulInteractiveElement, Styled, Window, div,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{colors, font_size, letter_spacing_em, radius, spacing};
use wings_ui::icon::icon;
use wings_ui::reveal::{RevealBar, RevealButton};
use wings_ui::scale::px;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};
use wings_ui::{Theme, TrackedDisplayText};

use crate::model::{
    ActionHandler, MessageRole, ReplyTo, ReplyToAuthor, TranscriptAction, TranscriptMessage,
    on_click_action,
};
use crate::reply_header::{reply_excerpt, reply_gate, reply_plate};
use crate::saved_job::render_saved_jobs;
use crate::turn_facts::{ReadAloud, reply_end_mark, turn_duration};
use crate::wait_status::tabular_nums;

#[path = "action_slot.rs"]
pub(crate) mod action_slot;

#[path = "reactions.rs"]
pub(crate) mod reactions;

/// Height and width of each square icon-only message action plate (`1.875rem` / `30px`,
/// `thread/redesign.css:504, 1534-1535`).
pub(crate) const ASSISTANT_ACTION_BAR_HEIGHT_PX: f32 = spacing::PORTAL_ROW_CHROME;
/// Gap between adjacent message action plates (`gap-1.5` / `6px`, `assistant-message.tsx:1478`).
pub(crate) const ACTION_BAR_GAP_PX: f32 = 6.0;
/// Glyph size inside each message action plate (`0.875rem` / `14px`, `styles.css:2768-2772`).
pub(crate) const ACTION_BUTTON_ICON_PX: f32 = 14.0;
/// Resting opacity of each button inside a revealed action bar (`styles.css:2702`).
pub(crate) const ACTION_BUTTON_REST_OPACITY: f32 = 0.5;
/// Hover timestamp line height (`12px * 1.4 = 16.8px`, `thread/redesign.css:753-755`).
const HOVER_TIMESTAMP_LINE_HEIGHT_PX: f32 = font_size::PORTAL_TYPE_META_SIZE * 1.4;
/// Hover timestamp letter spacing (`var(--portal-tracking-ui)` = `0.01em` at `12px`).
const HOVER_TIMESTAMP_TRACKING_PX: f32 =
    font_size::PORTAL_TYPE_META_SIZE * letter_spacing_em::PORTAL_TRACKING_UI;

static HOVER_TIME_DETAIL_FN: OnceLock<fn(i64) -> String> = OnceLock::new();

/// Registers the lazy hover-timestamp tooltip formatter (`wings-platform::local_time::format_hover_time_detail`).
pub fn set_hover_time_detail_formatter(f: fn(i64) -> String) {
    let _ = HOVER_TIME_DETAIL_FN.set(f);
}

fn format_hover_time_detail(target_ms: i64) -> String {
    HOVER_TIME_DETAIL_FN
        .get()
        .map_or_else(String::new, |f| f(target_ms))
}

pub(crate) fn effective_timestamp_ms(msg: &TranscriptMessage) -> Option<i64> {
    msg.completed_at_ms
        .filter(|&m| m > 0)
        .or_else(|| msg.created_at_ms.filter(|&m| m > 0))
}

pub(crate) use wings_ui::tooltip::tooltip_view as action_tooltip_view;

pub(crate) const ASSISTANT_MSG_GROUP: &str = "transcript-assistant-msg-group";

/// Draws a `30x30px` icon-only action plate (`redesign.css:1533-1544`, `styles.css:2702, 2755`).
pub(crate) fn action_plate(_id: &ElementId, glyph: Icon, theme: &Theme) -> Div {
    let rest_bg = theme.token_color("portal-raw-ink-2", colors::PORTAL_RAW_INK_2);
    let hover_bg = theme.token_color("portal-raw-ink-5", colors::PORTAL_RAW_INK_5);
    let rest_ink = theme.text_tertiary();
    let hover_ink = theme.text_primary();
    let btn_group = SharedString::new_static("transcript-action-btn");
    let face = icon(glyph, ACTION_BUTTON_ICON_PX, rest_ink);
    div()
        .group(btn_group.clone())
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(ASSISTANT_ACTION_BAR_HEIGHT_PX))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .bg(rest_bg)
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .font_weight(Theme::weight_regular())
        .text_color(rest_ink)
        .opacity(ACTION_BUTTON_REST_OPACITY)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg).text_color(hover_ink).opacity(1.0))
        .child(face.group_hover(btn_group, move |s| s.text_color(hover_ink)))
}

/// Builds an always-shown action plate with a Portal tooltip.
pub(crate) fn build_assistant_action_button(
    id: ElementId,
    glyph: Icon,
    label: &'static str,
    action: TranscriptAction,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let tooltip_theme = *theme;
    let click = on_click_action(handler, action);
    action_plate(&id, glyph, theme)
        .id(id)
        .timed_tooltip(TipKind::Default, move |_, cx| {
            action_tooltip_view(label, tooltip_theme, cx)
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |event, window, cx| {
            cx.stop_propagation();
            click(event, window, cx);
        })
}

/// The same plate as one button of a hover bar.
fn bar_action(
    id: String,
    glyph: Icon,
    label: &'static str,
    action: TranscriptAction,
    theme: &Theme,
    handler: &ActionHandler,
) -> RevealButton {
    let id = ElementId::Name(id.into());
    let face_id = id.clone();
    let theme = *theme;
    RevealButton::lazy(
        id,
        label,
        move || action_plate(&face_id, glyph, &theme),
        on_click_action(handler, action),
    )
    .tooltip(label)
}

/// The Reply button as one button of a hover bar.
pub(crate) fn bar_reply(
    id: String,
    action: TranscriptAction,
    theme: &Theme,
    handler: &ActionHandler,
) -> RevealButton {
    let label = strings::ASSISTANT_THREAD_REPLY;
    let click = on_click_action(handler, action);
    let theme = *theme;
    RevealButton::lazy(
        ElementId::Name(id.into()),
        label,
        move || reply_plate(&theme),
        click,
    )
    .tooltip(label)
    .radius(radius::RADIUS_MD)
}

/// Builds [`TranscriptAction::ReplyTo`] when `message_id` and its collapsed quote excerpt
/// are both non-empty (`user-reply-header.tsx:44-55`).
pub(crate) fn reply_action_for(
    author: ReplyToAuthor,
    message_id: &str,
    content: &str,
) -> Option<TranscriptAction> {
    if !reply_gate(false, Some(message_id), content).can_reply {
        return None;
    }
    Some(TranscriptAction::ReplyTo(ReplyTo {
        author,
        excerpt: reply_excerpt(content),
        message_id: Some(message_id.to_owned()),
        row_id: None,
    }))
}

/// Returns [`TranscriptAction::RegenerateMessage`] for a settled, non-empty assistant reply
/// (`assistant-message.tsx:1614-1616`, `Client::regenerate_turn`).
pub(crate) fn regenerate_action_for(msg: &TranscriptMessage) -> Option<TranscriptAction> {
    (msg.role == MessageRole::Assistant
        && !msg.streaming
        && !msg.facts.answers_delivered
        && !msg.id.trim().is_empty()
        && msg.error_card.is_none()
        && !msg.content.trim().is_empty())
    .then(|| TranscriptAction::RegenerateMessage(msg.id.clone()))
}

/// Returns [`TranscriptAction::EditMessage`] when `target_id` and `content` are both non-blank
/// (`user-message.tsx:421-433`, `Client::edit_message`).
pub(crate) fn edit_action_for(target_id: &str, content: &str) -> Option<TranscriptAction> {
    (!target_id.trim().is_empty() && !content.trim().is_empty())
        .then(|| TranscriptAction::EditMessage(target_id.to_owned()))
}

/// Builds the muted hover-revealed timestamp label when `timestamp` has non-whitespace text
/// (`message-hover-time.tsx:58-66`, `thread/redesign.css:753-755`).
pub(crate) fn build_hover_timestamp(timestamp: Option<&str>, theme: &Theme) -> Option<Div> {
    let text = timestamp?.trim();
    if text.is_empty() {
        return None;
    }
    Some(
        div()
            .flex_none()
            .mr(px(4.0))
            .px(px(2.0))
            .whitespace_nowrap()
            .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
            .line_height(px(HOVER_TIMESTAMP_LINE_HEIGHT_PX))
            .font_weight(Theme::weight_regular())
            .font_features(tabular_nums())
            .text_color(theme.text_tertiary())
            .debug_selector(|| "aui_msg-hover-time".to_owned())
            .child(TrackedDisplayText::new(
                text.to_owned(),
                HOVER_TIMESTAMP_TRACKING_PX,
            )),
    )
}

/// Builds the hover timestamp wrapped with Desktop's lazy `HoverTimeDetail` tooltip when
/// `target_ms` is present and the formatter is registered (`message-hover-time.tsx:31-35, 58`).
pub(crate) fn build_hover_timestamp_node(
    id: impl Into<SharedString>,
    timestamp: &str,
    target_ms: Option<i64>,
    theme: &Theme,
) -> Div {
    let Some(label) = build_hover_timestamp(Some(timestamp), theme) else {
        return div();
    };
    let Some(ms) = target_ms.filter(|_| HOVER_TIME_DETAIL_FN.get().is_some()) else {
        return label;
    };
    let tip_theme = *theme;
    div().flex_none().child(
        label
            .id(id.into())
            .timed_tooltip(TipKind::Default, move |_, cx| {
                let detail = format_hover_time_detail(ms);
                action_tooltip_view(&detail, tip_theme, cx)
            })
            .into_any_element(),
    )
}

/// Renders the hover-revealed `Reply`, optional timestamp, `Branch in new chat` (unless
/// already rendered inline), `Copy`, and `Refresh` action row beneath a settled assistant
/// message (`assistant-message.tsx:1597-1616`).
pub(crate) fn render_assistant_hover_actions(
    prefix: &str,
    msg: &TranscriptMessage,
    group_name: SharedString,
    theme: &Theme,
    handler: &ActionHandler,
) -> RevealBar {
    let layout = div()
        .flex_none()
        .flex()
        .items_center()
        .justify_end()
        .gap(px(ACTION_BAR_GAP_PX))
        .w_full()
        .h(px(ASSISTANT_ACTION_BAR_HEIGHT_PX))
        .mb(px(-ASSISTANT_ACTION_BAR_HEIGHT_PX))
        .debug_selector(|| "aui_msg-actions".to_owned());
    let id = SharedString::from(format!("{prefix}-actions"));
    let mut row = RevealBar::new(id, group_name, layout, theme).skip_when_hidden();

    if let Some(action) = reply_action_for(ReplyToAuthor::Assistant, &msg.id, &msg.content) {
        row = row.button(bar_reply(format!("{prefix}-reply"), action, theme, handler));
    }

    if let Some(ts) = msg
        .timestamp
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let (text, ms, tip_id, theme) = (
            ts.to_owned(),
            effective_timestamp_ms(msg),
            format!("{prefix}-hover-time"),
            *theme,
        );
        row = row.lazy_child(move || build_hover_timestamp_node(tip_id, &text, ms, &theme));
    }

    if msg.branch_label.is_none() {
        row = row.button(bar_action(
            format!("{prefix}-branch"),
            Icon::GitBranch,
            strings::ASSISTANT_THREAD_BRANCH_NEW_CHAT,
            TranscriptAction::BranchFrom(msg.id.clone()),
            theme,
            handler,
        ));
    }

    row = row.button(bar_action(
        format!("{prefix}-copy"),
        Icon::Copy,
        strings::ASSISTANT_THREAD_COPY,
        TranscriptAction::CopyCode(msg.content.clone()),
        theme,
        handler,
    ));

    if msg.facts.in_group {
        row = row.button(bar_action(
            format!("{prefix}-copy-response"),
            Icon::Copy,
            strings::ASSISTANT_THREAD_COPY_FULL_RESPONSE,
            TranscriptAction::CopyResponse(msg.id.clone()),
            theme,
            handler,
        ));
    }
    if let Some(read) = bar_read_aloud(prefix, msg, theme, handler) {
        row = row.button(read);
    }

    if let Some(action) = regenerate_action_for(msg) {
        row = row.button(bar_action(
            format!("{prefix}-regenerate"),
            Icon::UpdatesSync,
            strings::ASSISTANT_THREAD_REFRESH,
            action,
            theme,
            handler,
        ));
    }

    match reactions::assistant_react_button(prefix, msg, theme, handler) {
        Some(react) => {
            let react_id = react.id().clone();
            row.open_if(move |window, cx| reactions::is_open(&react_id, window, cx))
                .button(react.into_reveal_button())
        }
        None => row,
    }
}

/// Static GPUI hover group name shared between a user bubble slot and its action row.
/// Keeps sticky and inline rows distinct without leaking per-message keys in GPUI `GroupHitboxes`.
pub(crate) fn user_message_group_name(msg_id: &str) -> SharedString {
    if msg_id.starts_with("sticky-") {
        SharedString::new_static("transcript-sticky-user-msg-group")
    } else {
        SharedString::new_static("transcript-user-msg-group")
    }
}

/// Returns the action emitted when clicking the user message `Copy` button.
pub(crate) fn user_copy_action(content: &str) -> TranscriptAction {
    TranscriptAction::CopyCode(content.to_owned())
}

/// Test-only 4-argument wrapper retained for existing `widgets_tests` callers.
#[cfg(test)]
pub(crate) fn render_user_hover_actions(
    msg_id: &str,
    content: &str,
    theme: &Theme,
    handler: &ActionHandler,
) -> RevealBar {
    render_user_hover_actions_for_message(msg_id, "", content, theme, handler)
}

/// Reply, Edit and Copy for text that is no plain prompt.
pub(crate) fn render_user_hover_actions_for_message(
    msg_id: &str,
    target_id: &str,
    content: &str,
    theme: &Theme,
    handler: &ActionHandler,
) -> RevealBar {
    let msg = TranscriptMessage {
        id: target_id.to_owned(),
        content: content.to_owned(),
        ..TranscriptMessage::default()
    };
    crate::prompt_bar::render_prompt_actions(msg_id, &msg, theme, handler)
}

/// Reads the reply aloud, or stops (`assistant-message.tsx:1440-1512`). Shift reads the response.
fn bar_read_aloud(
    prefix: &str,
    msg: &TranscriptMessage,
    theme: &Theme,
    handler: &ActionHandler,
) -> Option<RevealButton> {
    let id = ElementId::Name(format!("{prefix}-read-aloud").into());
    let (glyph, label) = match msg.facts.read_aloud {
        ReadAloud::Off => return None,
        ReadAloud::Ready | ReadAloud::Blocked => {
            (Icon::AudioWaveform, strings::ASSISTANT_THREAD_READ_ALOUD)
        }
        ReadAloud::Preparing => (Icon::Loader, strings::ASSISTANT_THREAD_PREPARING_AUDIO),
        ReadAloud::Speaking => (Icon::VolumeX, strings::ASSISTANT_THREAD_STOP_READING),
    };
    let ready = matches!(msg.facts.read_aloud, ReadAloud::Ready | ReadAloud::Speaking);
    let tip = if msg.facts.read_aloud == ReadAloud::Ready && msg.facts.in_group {
        let hint = strings::ASSISTANT_THREAD_READ_ALOUD_FULL_RESPONSE_HINT;
        SharedString::from(format!("{label} ({hint})"))
    } else {
        label.into()
    };
    let face_id = id.clone();
    let theme = *theme;
    let (handler, message) = (ActionHandler::clone(handler), msg.id.clone());
    let click = move |event: &ClickEvent, window: &mut Window, cx: &mut App| {
        cx.stop_propagation();
        if ready {
            let full = event.modifiers().shift || window.modifiers().shift;
            let id = message.clone();
            handler(TranscriptAction::ReadAloud { id, full }, window, cx);
        }
    };
    let make_face = move || {
        if ready {
            action_plate(&face_id, glyph, &theme)
        } else {
            idle_plate(glyph, &theme)
        }
    };
    Some(RevealButton::lazy(id, label, make_face, click).tooltip(tip))
}

/// A plate that does nothing right now.
fn idle_plate(glyph: Icon, theme: &Theme) -> Div {
    let ink = theme.text_tertiary();
    let glyph = match glyph {
        Icon::Loader => wings_ui::icon::spinner(ACTION_BUTTON_ICON_PX, ink),
        glyph => icon(glyph, ACTION_BUTTON_ICON_PX, ink),
    };
    div()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(ASSISTANT_ACTION_BAR_HEIGHT_PX))
        .opacity(0.35)
        .child(glyph)
}

/// Wraps an assistant message body with its hover action bar (`assistant-message.tsx:1717-1744`).
/// Returns `col` unchanged when the bar is not mounted.
pub(crate) fn wrap_assistant_footer(
    prefix: &str,
    msg: &TranscriptMessage,
    col: Div,
    show_hover_actions: bool,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    // Right under the last words, closer than the parts of a reply are to each other.
    let end = reply_end_mark(msg.facts.end, theme);
    let saved = render_saved_jobs(prefix, msg, theme, handler);
    let col = if end.is_some() || saved.is_some() {
        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .child(col)
            .children(end)
            .children(saved)
    } else {
        col
    };
    if !show_hover_actions {
        return col;
    }
    // Same line as the hover bar, but always on screen.
    let duration = msg.facts.seconds.map(|seconds| {
        div()
            .flex()
            .items_center()
            .h(px(ASSISTANT_ACTION_BAR_HEIGHT_PX))
            .mb(px(-ASSISTANT_ACTION_BAR_HEIGHT_PX))
            .child(turn_duration(prefix, seconds, theme))
    });
    let group_name = SharedString::new_static(ASSISTANT_MSG_GROUP);
    let slot = action_slot::Slot::default();
    let group = div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .debug_selector(|| "transcript-assistant-message".to_owned())
        .group(group_name)
        .child(col)
        .children(duration)
        .children(reactions::assistant_reaction_chips(prefix, msg, handler))
        .child(slot.clone());
    slot.attach(group, prefix, msg, theme, handler, |bar| bar)
}

pub(crate) use reactions::wrap_user_reactions;

#[cfg(test)]
#[path = "message_actions_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "message_actions_extra_tests.rs"]
mod extra_tests;
