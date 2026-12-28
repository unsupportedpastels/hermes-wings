//! Inline message-edit mode banner rendered above the Portal composer card.
//!
//! Styled to match [`crate::reply_bar`] using shared `wings-tokens`, `wings-icons`,
//! and `wings-i18n` entries with zero hardcoded colors or UI strings.

use gpui::{
    App, ClickEvent, Div, ElementId, HighlightStyle, Hsla, InteractiveElement, MouseButton,
    ParentElement, SharedString, Stateful, StatefulInteractiveElement, Styled, StyledText, Window,
    div,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::colors;
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::scale::px;

use crate::menus::model_picker::stop_mouse_down;
use crate::model::{ActionHandler, ComposerAction, ComposerState, on_click_action};
use crate::names::Named;
use crate::reply_bar::{
    REPLY_BAR_DISMISS_RADIUS_PX, REPLY_BAR_DISMISS_SIZE_PX, REPLY_BAR_FONT_SIZE_PX,
    REPLY_BAR_GAP_PX, REPLY_BAR_ICON_PX, REPLY_BAR_LINE_HEIGHT_PX, REPLY_BAR_MARGIN_BOTTOM_PX,
    REPLY_BAR_MARGIN_X_PX, REPLY_BAR_PAD_X_PX, REPLY_BAR_PAD_Y_PX, REPLY_BAR_RADIUS_PX,
    reply_excerpt, wrap_with_reply_bar,
};
use crate::view::COMPOSER_MAX_WIDTH_PX;

/// Generated `wings-icons` glyph used for composer message-edit mode (`pencil`).
pub const EDIT_ICON: Icon = Icon::Pencil;

/// Localized banner label from `wings-i18n` (`assistant.thread.editMessage`).
///
/// The pinned `wings-i18n` catalog has no `"Editing message"` entry, so this reuses
/// Desktop's existing `assistant.thread.editMessage` string.
pub const EDIT_BANNER_LABEL: &str = strings::ASSISTANT_THREAD_EDIT_MESSAGE;

/// Localized cancel tooltip label from `wings-i18n` (`common.cancel`).
pub const EDIT_BANNER_CANCEL_LABEL: &str = strings::COMMON_CANCEL;

const SYNTHETIC_ROW_ID_PREFIX: &str = "history-synthetic-reply-row-";

/// Active user message target currently being edited in the composer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditingMessage {
    pub id: String,
    pub original_preview: String,
}

/// Dispatch decision for `ComposerAction::Submit` while inspecting edit mode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditSubmit {
    /// No message edit is active; continue with normal send dispatch.
    NotEditing,
    /// Edit mode is active, but dispatch is blocked (disabled or blank draft).
    Blocked,
    /// Route submission to edit `id` with trimmed non-empty `text` instead of sending.
    Dispatch { id: String, text: String },
}

impl EditSubmit {
    /// Extracts `(id, text)` when this decision is [`Self::Dispatch`].
    pub fn into_dispatch(self) -> Option<(String, String)> {
        match self {
            Self::Dispatch { id, text } => Some((id, text)),
            Self::NotEditing | Self::Blocked => None,
        }
    }
}

impl ComposerState {
    /// Returns a copy of `self` with [`Self::editing_message`] set to `editing`.
    #[must_use]
    pub fn with_editing_message(mut self, editing: Option<EditingMessage>) -> Self {
        self.editing_message = editing;
        self
    }

    /// Enters edit mode for `id` with `text`, clearing any pending quote-reply (mutually
    /// exclusive) and dismissing active completions.
    pub fn begin_edit(&mut self, id: String, text: String) {
        let original_preview = reply_excerpt(&text);
        self.pending_reply = None;
        self.editing_message = Some(EditingMessage {
            id,
            original_preview,
        });
        self.text = text;
        let _ = self.dismiss_completions();
    }
}

/// Clears active edit mode and draft text when editing, returning `true` if cleared.
pub(crate) fn cancel_edit(state: &mut ComposerState) -> bool {
    if state.editing_message.take().is_none() {
        return false;
    }
    state.text.clear();
    let _ = state.dismiss_completions();
    true
}

/// Evaluates whether `ComposerAction::Submit` should dispatch an edit, block, or send normally.
pub fn prepare_edit_submit(state: &ComposerState) -> EditSubmit {
    prepare_edit_submit_input(state, "")
}

/// Like [`prepare_edit_submit`], falling back to `input_text` when `state.text` is empty.
pub fn prepare_edit_submit_input(state: &ComposerState, input_text: &str) -> EditSubmit {
    let Some(edit) = state.editing_message.as_ref() else {
        return EditSubmit::NotEditing;
    };
    if state.send_disabled {
        return EditSubmit::Blocked;
    }
    let raw = if state.text.is_empty() && !input_text.is_empty() {
        input_text
    } else {
        state.text.as_str()
    };
    let text = raw.trim();
    if text.is_empty() {
        return EditSubmit::Blocked;
    }
    EditSubmit::Dispatch {
        id: edit.id.clone(),
        text: text.to_owned(),
    }
}

/// Resolves `msg_id` (`"row-<key>"`, `"history-synthetic-reply-row-<durable>"`, or a positive
/// decimal durable ID) against `(row_key, durable_id, is_user)` entries, preferring an exact
/// `row-<key>` match over a durable-ID fallback.
pub fn find_edit_row(
    rows: impl IntoIterator<Item = (u64, Option<u64>, bool)>,
    msg_id: &str,
) -> Option<usize> {
    let row_key = msg_id
        .strip_prefix("row-")
        .and_then(|raw| raw.parse::<u64>().ok());
    let durable = msg_id
        .strip_prefix(SYNTHETIC_ROW_ID_PREFIX)
        .unwrap_or(msg_id)
        .parse::<u64>()
        .ok()
        .filter(|&id| id > 0);
    if row_key.is_none() && durable.is_none() {
        return None;
    }
    let mut dur_match = None;
    for (idx, (key, dur_id, is_user)) in rows.into_iter().enumerate() {
        if !is_user {
            continue;
        }
        if row_key == Some(key) {
            return Some(idx);
        }
        if dur_match.is_none() && durable.is_some() && dur_id == durable {
            dur_match = Some(idx);
        }
    }
    dur_match
}

/// Returns the `(prefix, excerpt)` pair displayed inside the edit banner, collapsing whitespace
/// and truncating the preview UTF-8-safely to the shared reply-excerpt limit.
pub fn edit_banner_text(target: &EditingMessage) -> (String, String) {
    let excerpt = reply_excerpt(&target.original_preview);
    if excerpt.is_empty() {
        (EDIT_BANNER_LABEL.to_owned(), excerpt)
    } else {
        (format!("{EDIT_BANNER_LABEL}: "), excerpt)
    }
}

fn build_styled_line(
    prefix: &str,
    excerpt: &str,
    prefix_color: Hsla,
    excerpt_color: Hsla,
) -> StyledText {
    let mut full = String::with_capacity(prefix.len() + excerpt.len());
    full.push_str(prefix);
    full.push_str(excerpt);
    let mut highlights = Vec::new();
    if !prefix.is_empty() && prefix_color != excerpt_color {
        let fade_out = (excerpt_color.a > prefix_color.a.max(0.0))
            .then(|| (1.0 - prefix_color.a / excerpt_color.a).clamp(0.0, 1.0));
        highlights.push((
            0..prefix.len(),
            HighlightStyle {
                color: Some(prefix_color),
                fade_out,
                ..HighlightStyle::default()
            },
        ));
    }
    StyledText::new(full).with_highlights(highlights)
}

fn build_body_row(body_id: ElementId, styled_line: StyledText, tertiary: Hsla) -> Stateful<Div> {
    div()
        .id(body_id)
        .flex()
        .min_w_0()
        .flex_1()
        .items_center()
        .gap(px(REPLY_BAR_GAP_PX))
        .text_left()
        .cursor_default()
        .debug_selector(|| "composer-edit-banner-body".to_owned())
        .child(div().flex_none().flex().items_center().child(icon(
            EDIT_ICON,
            REPLY_BAR_ICON_PX,
            tertiary,
        )))
        .child(div().min_w_0().flex_1().truncate().child(styled_line))
}

fn dismiss_button_ids(root_id: &ElementId) -> (ElementId, SharedString) {
    (
        ElementId::Name(SharedString::from(format!("{root_id:?}-dismiss"))),
        // Static group name so GPUI's `GroupHitboxes` map does not retain per-root keys.
        SharedString::new_static("composer-edit-banner-dismiss"),
    )
}

fn build_dismiss_button(
    dismiss_id: ElementId,
    group_name: SharedString,
    theme: &Theme,
    on_dismiss: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let rest_ink = theme.token_color("ui-text-tertiary", colors::UI_TEXT_TERTIARY);
    let hover_ink = theme.token_color("foreground", colors::FOREGROUND);
    let hover_bg = theme.token_color(
        "ui-control-hover-background",
        colors::UI_CONTROL_HOVER_BACKGROUND,
    );
    div()
        .id(dismiss_id)
        .group(group_name.clone())
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(REPLY_BAR_DISMISS_SIZE_PX))
        .rounded(px(REPLY_BAR_DISMISS_RADIUS_PX))
        .bg(theme.transparent())
        .text_color(rest_ink)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg).text_color(hover_ink))
        .named(EDIT_BANNER_CANCEL_LABEL, true, theme)
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .on_click(move |event, window, cx| {
            cx.stop_propagation();
            on_dismiss(event, window, cx);
        })
        .debug_selector(|| "composer-edit-banner-dismiss".to_owned())
        .child(
            icon(Icon::Close, REPLY_BAR_ICON_PX, rest_ink)
                .group_hover(group_name, move |s| s.text_color(hover_ink)),
        )
}

/// Renders the compact message-edit banner above the composer card.
pub fn render_edit_banner(
    target: &EditingMessage,
    theme: &Theme,
    id: impl Into<ElementId>,
    on_dismiss: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let root_id = id.into();
    let body_id = ElementId::Name(SharedString::from(format!("{root_id:?}-body")));
    let (dismiss_id, dismiss_group) = dismiss_button_ids(&root_id);

    let bg = theme.token_color("ui-bg-elevated", colors::UI_BG_ELEVATED);
    let border = theme.token_color("ui-stroke-tertiary", colors::UI_STROKE_TERTIARY);
    let tertiary = theme.token_color("ui-text-tertiary", colors::UI_TEXT_TERTIARY);
    let secondary = theme.token_color("ui-text-secondary", colors::UI_TEXT_SECONDARY);

    let (prefix, excerpt) = edit_banner_text(target);
    let styled_line = build_styled_line(&prefix, &excerpt, tertiary, secondary);
    let body_el = build_body_row(body_id, styled_line, tertiary);
    let dismiss_el = build_dismiss_button(dismiss_id, dismiss_group, theme, on_dismiss);

    div()
        .id(root_id)
        .mx(px(REPLY_BAR_MARGIN_X_PX))
        .mb(px(REPLY_BAR_MARGIN_BOTTOM_PX))
        .flex()
        .min_w_0()
        .items_center()
        .gap(px(REPLY_BAR_GAP_PX))
        .rounded(px(REPLY_BAR_RADIUS_PX))
        .border_1()
        .border_color(border)
        .bg(bg)
        .px(px(REPLY_BAR_PAD_X_PX))
        .py(px(REPLY_BAR_PAD_Y_PX))
        .text_size(px(REPLY_BAR_FONT_SIZE_PX))
        .line_height(px(REPLY_BAR_LINE_HEIGHT_PX))
        .text_color(secondary)
        .debug_selector(|| "composer-edit-banner".to_owned())
        .child(body_el)
        .child(dismiss_el)
}

/// Renders the edit banner when `target` is `Some`, returning `None` otherwise.
pub fn render_edit_banner_if_some(
    target: Option<&EditingMessage>,
    theme: &Theme,
    id: impl Into<ElementId>,
    on_dismiss: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Option<Stateful<Div>> {
    target.map(|edit| render_edit_banner(edit, theme, id, on_dismiss))
}

/// Prepends the edit banner immediately above `surface` when `target` is `Some`, leaving
/// `surface` untouched otherwise.
pub(crate) fn wrap_with_edit_banner(
    surface: Div,
    target: Option<&EditingMessage>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let Some(target) = target else {
        return surface;
    };
    let on_dismiss = on_click_action(handler, ComposerAction::CancelEdit);
    let bar = render_edit_banner(target, theme, "composer-edit-banner", on_dismiss);
    div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .max_w(px(COMPOSER_MAX_WIDTH_PX))
        .child(bar)
        .child(surface)
}

fn queued_edit_button(
    id: &'static str,
    label: &'static str,
    primary: bool,
    action: ComposerAction,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let (bg, fg, hover_bg) = if primary {
        (theme.brand(), theme.text_on_brand(), theme.brand_hover())
    } else {
        (
            theme.transparent(),
            theme.token_color("ui-text-secondary", colors::UI_TEXT_SECONDARY),
            theme.token_color(
                "ui-control-hover-background",
                colors::UI_CONTROL_HOVER_BACKGROUND,
            ),
        )
    };
    let click = on_click_action(handler, action);
    div()
        .id(id)
        .flex_none()
        .px(px(6.0))
        .py(px(1.0))
        .rounded(px(REPLY_BAR_DISMISS_RADIUS_PX))
        .bg(bg)
        .text_color(fg)
        .font_weight(Theme::weight_medium())
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .on_click(move |ev, window, cx| {
            cx.stop_propagation();
            click(ev, window, cx);
        })
        .debug_selector(move || id.to_owned())
        .child(label)
}

/// Renders the inline queued-turn edit banner (`Cancel` / `Save`) above the composer card.
pub(crate) fn render_queued_edit_banner(theme: &Theme, handler: &ActionHandler) -> Stateful<Div> {
    let bg = theme.token_color("ui-bg-elevated", colors::UI_BG_ELEVATED);
    let border = theme.token_color("ui-stroke-tertiary", colors::UI_STROKE_TERTIARY);
    let accent = theme.brand();
    let secondary = theme.token_color("ui-text-secondary", colors::UI_TEXT_SECONDARY);
    div()
        .id("composer-queued-edit-banner")
        .mx(px(REPLY_BAR_MARGIN_X_PX))
        .mb(px(REPLY_BAR_MARGIN_BOTTOM_PX))
        .flex()
        .min_w_0()
        .items_center()
        .gap(px(REPLY_BAR_GAP_PX))
        .rounded(px(REPLY_BAR_RADIUS_PX))
        .border_1()
        .border_color(border)
        .bg(bg)
        .px(px(REPLY_BAR_PAD_X_PX))
        .py(px(REPLY_BAR_PAD_Y_PX))
        .text_size(px(REPLY_BAR_FONT_SIZE_PX))
        .line_height(px(REPLY_BAR_LINE_HEIGHT_PX))
        .text_color(secondary)
        .debug_selector(|| "composer-queued-edit-banner".to_owned())
        .child(icon(EDIT_ICON, REPLY_BAR_ICON_PX, accent))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(strings::COMPOSER_EDITING_QUEUED_IN_COMPOSER),
        )
        .child(queued_edit_button(
            "composer-queue-edit-cancel",
            strings::COMMON_CANCEL,
            false,
            ComposerAction::CancelQueuedEdit,
            theme,
            handler,
        ))
        .child(queued_edit_button(
            "composer-queue-edit-save",
            strings::COMMON_SAVE,
            true,
            ComposerAction::SaveQueuedEdit,
            theme,
            handler,
        ))
}

/// Wraps `surface` with the active transcript-edit banner, queued-edit banner (plus any
/// attached quote-reply bar), or standalone quote-reply bar.
pub(crate) fn wrap_composer_banner(
    surface: Div,
    state: &ComposerState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    if let Some(edit) = state.editing_message.as_ref() {
        return wrap_with_edit_banner(surface, Some(edit), theme, handler);
    }
    let surface = wrap_with_reply_bar(surface, state.pending_reply.as_ref(), theme, handler);
    if state.queue_ui.editing_id.is_some() {
        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .max_w(px(COMPOSER_MAX_WIDTH_PX))
            .child(render_queued_edit_banner(theme, handler))
            .child(surface)
    } else {
        surface
    }
}
