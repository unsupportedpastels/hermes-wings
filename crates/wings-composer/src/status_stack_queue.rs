//! Collapsible running-turn message queue section rendered inside the
//! above-composer status stack tray, matching Hermes Desktop `6ecdb1f`
//! `app/chat/composer/queue-panel.tsx` and `components/chat/status-row.tsx`.

use gpui::{
    AnyElement, Div, InteractiveElement, IntoElement, MouseButton, ParentElement, SharedString,
    Stateful, StatefulInteractiveElement, Styled, div,
};
use wings_i18n::generated::{format_plural, strings as s};
use wings_icons::generated::Icon;
use wings_protocol::core::queue::detached_hold::state::{DetachedHoldAction, DetachedHoldView};
use wings_tokens::generated::{font_size as fs, line_height_px as lh, radius};
use wings_ui::Theme;
use wings_ui::scale::px;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};

use crate::menus::model_picker::stop_mouse_down;
use crate::model::{ActionHandler, ComposerAction, ComposerState, on_click_action};
use crate::toolbar::build_voice_tooltip;

#[path = "status_stack_detached_hold.rs"]
pub(crate) mod detached_hold;
#[path = "status_stack_waiting.rs"]
mod waiting;
use waiting::{is_waiting, render_waiting_row};

use super::rows::{
    ActionButton, BarButton, ROW_INSET_LEFT_PX, ROW_INSET_RIGHT_PX, ROW_NEST_PX, Row, RowText,
    action_button, dismiss_button, glyph_el, keyboard_stop, text_column,
};
use super::{
    ROW_MIN_H, ROW_MUTED_ALPHA, SECTION_BODY_PB_PX, SECTION_ICON_OPACITY, SectionSpec, fmt_i18n,
    render_section, render_section_body, row_flex,
};

pub(crate) const QUEUE_SECTION_ID: &str = "composer-status-stack-queue";
pub(crate) const QUEUE_BODY_ID: &str = "composer-status-stack-queue-body";
const ACTION_BTN_PX: f32 = 20.0;
/// Notes under a queued message (`text-[0.64rem]`).
const NOTE_TEXT_PX: f32 = 10.24;
/// Tallest an expanded message gets before it scrolls (`max-h-40`).
const EXPANDED_MAX_H_PX: f32 = 160.0;
/// Room one queued message may need: two lines of text and its notes.
pub(crate) const QUEUE_ROW_WANT_PX: f32 = 58.0;

/// Host-projected composer queue interaction state for the active tab.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QueueUiState {
    /// Identifier of the queued entry currently loaded into the composer for editing.
    pub editing_id: Option<String>,
    /// `true` when explicit `Stop` parked the queue until resumed or submitted.
    pub parked: bool,
    /// `true` when the queue header displays the paused icon and copy.
    pub paused: bool,
    /// `true` when the current busy draft may be steered mid-turn via `session.steer`.
    pub can_steer_draft: bool,
    /// `true` when a blocking approval/clarify prompt is waiting on the active tab.
    pub card_waiting: bool,
    /// `true` when the active tab cannot accept another queued prompt.
    pub full: bool,
    /// Rows held until plugins have looked at them.
    pub waiting: Vec<String>,
    /// View and plugin name while a send is taking longer than usual.
    pub plugin_delay: Option<(u64, String)>,
    pub skip_plugins: Option<String>,
}

/// Compact queued user prompt projected from `wings_protocol::core::queue::QueuedPrompt`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QueuedMessageItem {
    /// Client-assigned queued prompt identifier.
    pub id: String,
    /// Prompt text preview (normalized to one line when collapsed, multiline when expanded).
    pub preview: String,
    /// Number of staged attachments carried by this queued prompt.
    pub attachment_count: usize,
    /// `true` when this entry can currently be redirected mid-turn via `session.steer`.
    pub can_steer: bool,
    /// `true` while this entry is loaded into the composer for inline editing.
    pub is_editing: bool,
    /// `true` while a `session.steer` RPC is in flight for this entry.
    pub is_steering: bool,
    /// `true` when the long/multiline preview is expanded in place.
    pub expanded: bool,
    /// `true` when the preview exceeds a single compact line and can be expanded.
    pub can_expand: bool,
    /// `true` when this entry is owned by the canonical gateway's durable FIFO.
    pub is_server_owned: bool,
    /// `true` when a server-owned entry advertises the `"replace"` control.
    pub can_replace: bool,
    /// `true` when a server-owned turn was lost across a restart (`status == "unknown"`).
    pub is_lost: bool,
    /// `true` when this entry is an unconfirmed optimistic submission without a server ID yet.
    pub is_optimistic: bool,
    /// `true` when the gateway queued this entry itself (`automation: true`), not the user.
    pub automatic: bool,
    /// Pause state while this lost turn's detached worker may still be running.
    pub detached_hold: Option<DetachedHoldView>,
}

/// Returns `true` when the queue tray needs vertical room beyond its 26px collapsed header.
pub(crate) fn is_queue_section_open(state: &ComposerState) -> bool {
    state
        .queued_messages
        .iter()
        .any(|item| state.queue_expanded || item.is_lost || is_waiting(state, item))
}

/// Queued entries listed in the panel: everything except held admissions, whose
/// controls the pause row replaces.
pub(crate) fn panel_items(state: &ComposerState) -> Vec<&QueuedMessageItem> {
    state
        .queued_messages
        .iter()
        .filter(|item| item.detached_hold.is_none())
        .collect()
}

/// Removes the queued message matching `id`, returning `true` when removed.
pub(crate) fn remove_item(items: &mut Vec<QueuedMessageItem>, id: &str) -> bool {
    let before = items.len();
    items.retain(|item| item.id != id);
    items.len() != before
}

/// Formats `composer.queued` (`"{count} Queued"`) from `wings-i18n`.
pub(crate) fn queue_section_label(count: usize) -> String {
    fmt_i18n("composer.queued", &[("{count}", &count.to_string())])
}

/// Formats `composer.queuedPaused` (`"{count} Queued — paused"`) from `wings-i18n`.
pub(crate) fn queue_paused_label(count: usize) -> String {
    fmt_i18n("composer.queuedPaused", &[("{count}", &count.to_string())])
}

/// Formats the queue header label, appending `"· N automatic"` when `automatic > 0`.
pub(crate) fn queue_header_label(count: usize, automatic: usize, paused: bool) -> String {
    let base = if paused {
        queue_paused_label(count)
    } else {
        queue_section_label(count)
    };
    if automatic > 0 {
        format!(
            "{base} \u{b7} {}",
            wings_i18n::text(
                "composer.queuedAutomatic",
                &[("count", &automatic.to_string())]
            )
        )
    } else {
        base
    }
}

pub(crate) fn queue_row_icon(item: &QueuedMessageItem) -> Icon {
    if item.automatic {
        Icon::Robot
    } else {
        Icon::Chats
    }
}

pub(crate) fn queue_row_tone(item: &QueuedMessageItem, theme: &Theme) -> RowText {
    if item.automatic {
        RowText::tinted(theme.text_muted().opacity(ROW_MUTED_ALPHA))
    } else {
        RowText::normal(theme)
    }
}

/// Formats `composer.attachments` (`"1 attachment"` / `"N attachments"`) when `count > 0`.
pub(crate) fn attachment_count_label(count: usize) -> Option<String> {
    (count > 0)
        .then(|| format_plural("composer.attachments", count).unwrap_or_else(|| format!("{count}")))
}

/// Collapses internal whitespace and newlines to single spaces for compact row display,
/// falling back to `wings-i18n` attachment-only / empty-turn copy when blank.
pub(crate) fn single_line_preview(raw: &str, attachment_count: usize) -> String {
    let mut out = String::new();
    for part in raw.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(part);
    }
    if !out.is_empty() {
        out
    } else if attachment_count > 0 {
        s::COMPOSER_ATTACHMENT_ONLY.to_owned()
    } else {
        s::COMPOSER_EMPTY_TURN.to_owned()
    }
}

fn expanded_preview(raw: &str, attachment_count: usize) -> String {
    let trimmed = raw.trim();
    if !trimmed.is_empty() {
        trimmed.to_owned()
    } else if attachment_count > 0 {
        s::COMPOSER_ATTACHMENT_ONLY.to_owned()
    } else {
        s::COMPOSER_EMPTY_TURN.to_owned()
    }
}

fn render_discard_lost_button(
    idx: usize,
    id: &str,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let tip_theme = *theme;
    let hover_bg = theme.control_hover();
    let click = on_click_action(handler, ComposerAction::RemoveQueuedMessage(id.to_owned()));
    let button = row_flex()
        .id(SharedString::from(format!(
            "composer-queue-discard-{idx}-{id}"
        )))
        .flex_none()
        .px(px(6.0))
        .py(px(1.0))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .cursor_pointer()
        .bg(theme.badge_neutral_fill())
        .text_color(theme.badge_neutral_ink())
        .text_size(px(fs::PORTAL_TYPE_KEYCAP_SIZE))
        .font_weight(Theme::weight_medium())
        .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
        .hover(move |st| st.bg(hover_bg))
        .timed_tooltip(TipKind::Default, move |_, cx| {
            build_voice_tooltip(s::COMPOSER_QUEUE_LOST_DISCARD_TIP, tip_theme, cx)
        })
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .on_click(move |ev, window, cx| {
            cx.stop_propagation();
            click(ev, window, cx);
        })
        .debug_selector(|| "queue-lost-discard".to_owned())
        .child(s::COMPOSER_QUEUE_LOST_DISCARD);
    keyboard_stop(button, theme)
}

fn render_resume_button(theme: &Theme, handler: &ActionHandler) -> Stateful<Div> {
    let tip_theme = *theme;
    let hover_bg = theme.control_hover();
    let click = on_click_action(handler, ComposerAction::ResumeQueue);
    let button = row_flex()
        .id("composer-queue-resume")
        .flex_none()
        .px(px(6.0))
        .py(px(1.0))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .cursor_pointer()
        .bg(theme.badge_neutral_fill())
        .text_color(theme.badge_neutral_ink())
        .text_size(px(fs::PORTAL_TYPE_KEYCAP_SIZE))
        .font_weight(Theme::weight_medium())
        .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
        .hover(move |st| st.bg(hover_bg))
        .timed_tooltip(TipKind::Default, move |_, cx| {
            build_voice_tooltip(s::COMPOSER_QUEUE_RESUME_TIP, tip_theme, cx)
        })
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .on_click(move |ev, window, cx| {
            cx.stop_propagation();
            click(ev, window, cx);
        })
        .debug_selector(|| "composer-queue-resume".to_owned())
        .child(s::COMPOSER_QUEUE_RESUME);
    keyboard_stop(button, theme)
}

/// The text, notes and buttons of one queued message (`queue-panel.tsx`).
pub(crate) fn render_queue_row(
    idx: usize,
    item: &QueuedMessageItem,
    busy: bool,
    editing_any: bool,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let dismiss = dismiss_button(
        format!("composer-queue-dismiss-{idx}-{}", item.id),
        s::COMPOSER_QUEUE_DELETE,
        "status-dismiss",
        (!item.is_optimistic).then(|| ComposerAction::RemoveQueuedMessage(item.id.clone())),
        theme,
        handler,
    );
    let glyph = theme.text_muted().opacity(SECTION_ICON_OPACITY);
    let mut row = Row::new(format!("composer-queue-row-{idx}-{}", item.id))
        .leading(glyph_el(queue_row_icon(item), glyph))
        .actions(
            queue_row_buttons(idx, item, busy, editing_any, theme, handler),
            item.is_editing || item.is_lost,
        );
    row.dismiss = Some(dismiss);
    let row = row.build(queue_row_text(idx, item, theme), theme);
    if item.is_editing {
        // The ring takes one pixel from the padding, so the text stays where it is.
        row.bg(theme.row_hover())
            .border_1()
            .border_color(theme.focus_ring().opacity(0.4))
            .pl(px(ROW_INSET_LEFT_PX + ROW_NEST_PX - 1.0))
            .pr(px(ROW_INSET_RIGHT_PX - 1.0))
            .py(px(3.0))
    } else {
        row
    }
}

fn queue_row_text(idx: usize, item: &QueuedMessageItem, theme: &Theme) -> Div {
    let preview: AnyElement = if item.expanded {
        div()
            .id(SharedString::from(format!("composer-queue-full-{idx}")))
            .max_h(px(EXPANDED_MAX_H_PX))
            .overflow_y_scroll()
            .pr(px(4.0))
            .child(expanded_preview(&item.preview, item.attachment_count))
            .into_any_element()
    } else {
        div()
            .line_clamp(2)
            .text_ellipsis()
            .child(single_line_preview(&item.preview, item.attachment_count))
            .into_any_element()
    };
    let auto = item.automatic.then(|| {
        div()
            .debug_selector(|| "composer-queue-automatic-note".to_owned())
            .child(s::COMPOSER_QUEUE_AUTOMATIC_NOTE)
    });
    let lost = item.is_lost.then_some(s::COMPOSER_QUEUE_LOST_NOTE);
    let files = attachment_count_label(item.attachment_count);
    let editing = item.is_editing.then(|| {
        div()
            .text_color(theme.brand())
            .debug_selector(|| "composer-queue-editing-note".to_owned())
            .child(s::COMPOSER_EDITING_IN_COMPOSER)
    });
    let noted = auto.is_some() || lost.is_some() || files.is_some() || editing.is_some();
    let notes = noted.then(|| {
        row_flex()
            .mt(px(2.0))
            .gap(px(6.0))
            .text_size(px(NOTE_TEXT_PX))
            .text_color(theme.text_muted().opacity(ROW_MUTED_ALPHA))
            .debug_selector(|| "composer-queue-notes".to_owned())
            .children(auto)
            .children(lost)
            .children(files)
            .children(editing)
    });
    text_column(queue_row_tone(item, theme))
        .debug_selector(|| "composer-queue-text".to_owned())
        .child(preview)
        .children(notes)
}

/// Expand, then Discard for a lost turn, else Edit, Steer and Send where the row's owner allows.
fn queue_row_buttons(
    idx: usize,
    item: &QueuedMessageItem,
    busy: bool,
    editing_any: bool,
    theme: &Theme,
    handler: &ActionHandler,
) -> Vec<BarButton> {
    let button = |icon, tip, selector: &'static str, action| {
        let spec = ActionButton {
            id: SharedString::from(format!("{selector}-{idx}-{}", item.id)),
            icon,
            tip: SharedString::new_static(tip),
            selector,
            action,
            label: None,
            size: ACTION_BTN_PX,
            destructive: false,
        };
        action_button(spec, theme, handler)
    };
    let mut buttons = Vec::new();
    if item.can_expand {
        let (glyph, tip) = if item.expanded {
            (Icon::ChevronUp, s::COMPOSER_QUEUE_COLLAPSE)
        } else {
            (Icon::ChevronDown, s::COMPOSER_QUEUE_EXPAND)
        };
        let row_id = DetachedHoldAction::encode_queue_row_id(&item.id);
        let toggle = Some(ComposerAction::ToggleQueuedExpand(row_id));
        buttons.push(button(glyph, tip, "composer-queue-toggle", toggle));
    }
    if item.is_lost {
        let discard = render_discard_lost_button(idx, &item.id, theme, handler);
        buttons.push(BarButton::Off(discard.into_any_element()));
        return buttons;
    }
    let locked = item.is_editing || item.is_steering;
    if !item.is_server_owned || item.can_replace {
        let blocked = (editing_any && !item.is_editing) || item.is_steering;
        let edit = (!blocked).then(|| ComposerAction::EditQueuedMessage(item.id.clone()));
        let tip = s::COMPOSER_QUEUE_EDIT;
        buttons.push(button(Icon::Pencil, tip, "composer-queue-edit", edit));
    }
    if busy && (item.can_steer || item.is_steering) {
        let steer = (!locked && item.can_steer)
            .then(|| ComposerAction::SteerQueuedMessage(item.id.clone()));
        let tip = s::COMPOSER_QUEUE_STEER;
        buttons.push(button(Icon::Joystick, tip, "composer-queue-steer", steer));
    }
    if !item.is_server_owned {
        let send = (!locked).then(|| ComposerAction::SendQueuedNow(item.id.clone()));
        let tip = if busy {
            s::COMPOSER_QUEUE_SEND_NEXT
        } else {
            s::COMPOSER_QUEUE_SEND
        };
        let selector = "composer-queue-send-now";
        buttons.push(button(Icon::CornerDownLeft, tip, selector, send));
    }
    buttons
}

/// Renders the queue slot: the detached-worker pause row, then the panel of remaining
/// entries. A hold never hides unrelated queued work.
pub(crate) fn render_queue_section(
    state: &ComposerState,
    body_max_h: f32,
    theme: &Theme,
    handler: &ActionHandler,
) -> Option<Div> {
    let held = state.queued_messages.iter();
    let Some(view) = held.filter_map(|i| i.detached_hold.as_ref()).next() else {
        return render_queue_panel(state, body_max_h, theme, handler);
    };
    let body_h = (body_max_h - detached_hold::pause_reserved_h(view)).max(ROW_MIN_H);
    let pause = detached_hold::DetachedHoldPause {
        view: view.clone(),
        theme: *theme,
        handler: handler.clone(),
    };
    let slot = div().flex().flex_col().flex_none().w_full().min_w_0();
    Some(
        slot.debug_selector(|| "composer-queue-slot".to_owned())
            .child(pause)
            .children(render_queue_panel(state, body_h, theme, handler)),
    )
}

/// Renders the collapsible queued-messages [`SectionSpec`] when non-empty.
fn render_queue_panel(
    state: &ComposerState,
    body_max_h: f32,
    theme: &Theme,
    handler: &ActionHandler,
) -> Option<Div> {
    let items = panel_items(state);
    let count = items.len();
    if count == 0 {
        return None;
    }
    let editing_any = state.queue_ui.editing_id.is_some();
    let rows: Option<Vec<AnyElement>> = state.queue_expanded.then(|| {
        items
            .iter()
            .enumerate()
            .map(|(idx, item)| {
                if is_waiting(state, item) {
                    return render_waiting_row(idx, item, &state.queue_ui, theme, handler)
                        .into_any_element();
                }
                render_queue_row(idx, item, state.busy, editing_any, theme, handler)
                    .into_any_element()
            })
            .collect()
    });
    let paused = state.queue_ui.paused || items.iter().any(|i| i.is_lost);
    let automatic = items.iter().filter(|i| i.automatic).count();
    let glyph = if paused { Icon::Pause } else { Icon::Layers };
    let label = queue_header_label(count, automatic, paused);
    let accessory = state
        .queue_ui
        .parked
        .then(|| render_resume_button(theme, handler).into_any_element());
    let spec = SectionSpec {
        id: QUEUE_SECTION_ID,
        body_id: QUEUE_BODY_ID,
        glyph,
        glyph_color: None,
        label,
        collapsed_indicator: None,
        accessory,
        toggle_action: ComposerAction::ToggleQueueSection,
        body_max_h,
        scroll_body: true,
        rows,
    };
    let mut sec = render_section(spec, theme, handler);
    if !state.queue_expanded {
        let lost_rows: Vec<AnyElement> = items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.is_lost || is_waiting(state, item))
            .map(|(idx, item)| {
                if is_waiting(state, item) {
                    return render_waiting_row(idx, item, &state.queue_ui, theme, handler)
                        .into_any_element();
                }
                render_queue_row(idx, item, state.busy, editing_any, theme, handler)
                    .into_any_element()
            })
            .collect();
        if !lost_rows.is_empty() {
            let cap = QUEUE_ROW_WANT_PX * (lost_rows.len().min(3) as f32) + SECTION_BODY_PB_PX;
            sec = sec.child(render_section_body(
                "composer-status-stack-queue-lost",
                body_max_h.max(cap),
                true,
                lost_rows,
            ));
        }
    }
    Some(sec)
}

#[cfg(test)]
#[path = "status_stack_queue_fix_tests.rs"]
mod fix_tests;
#[cfg(test)]
#[path = "status_stack_queue_tests.rs"]
mod tests;
