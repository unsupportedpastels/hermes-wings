//! "Always allow…" confirmation (`approval.tsx` dialogs, measured on main `fefaa46`).
//!
//! It draws the request it was opened for, whole: the command wraps and scrolls inside its box.
use std::rc::Rc;
use wings_ui::scale::px;

use gpui::{
    AnyElement, App, Deferred, Div, ElementId, FocusHandle, FontWeight, InteractiveElement,
    IntoElement, MouseButton, ParentElement, SharedString, Stateful, StatefulInteractiveElement,
    Styled, Window, div,
};
use wings_i18n::generated::strings as s;
use wings_icons::generated::Icon;
use wings_protocol::core::ApprovalKind;
use wings_tokens::generated::colors::{
    PORTAL_SURFACE_DANGER_SOLID, PORTAL_SURFACE_ELEVATED, PORTAL_TEXT_ON_DANGER,
    UI_CHAT_SURFACE_BACKGROUND,
};
use wings_tokens::generated::{font_size, radius};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::reveal::{RevealBar, RevealButton};
use wings_ui::theme::FONT_MONO;
use wings_ui::tracked_text::TrackedDisplayText;
use wings_ui::z_order::{MODAL_BACKDROP, MODAL_CONTENT, deferred_layer};

use crate::approval_facts_view::{fill, render_target};
use crate::approval_state::{AlwaysConfirm, ApprovalUi, ApprovalUiAction as Ua};
use crate::model::{ActionHandler, TranscriptAction, on_click_action};
use crate::scrollbar::render_overlay_scrollbar;

/// Dialog width (`max-w-md`).
const DIALOG_WIDTH_PX: f32 = 448.0;
const DIALOG_PAD_PX: f32 = 24.0;
/// Footer button height at the `sm` size.
const BUTTON_HEIGHT_PX: f32 = 27.6;
/// Tallest command box before it scrolls (`max-h-32`).
const COMMAND_MAX_HEIGHT_PX: f32 = 128.0;

fn copy(confirm: &AlwaysConfirm) -> (&'static str, String) {
    match confirm.card.facts.kind {
        ApprovalKind::Schedule | ApprovalKind::ScheduleEdit => (
            s::ASSISTANT_APPROVAL_SCHEDULE_ALWAYS_TITLE,
            s::ASSISTANT_APPROVAL_SCHEDULE_ALWAYS_DESCRIPTION.to_owned(),
        ),
        ApprovalKind::Command => (
            s::ASSISTANT_APPROVAL_ALWAYS_TITLE,
            fill(
                "assistant.approval.alwaysDescription",
                &confirm.card.facts.description,
            ),
        ),
        ApprovalKind::Folder => (
            s::ASSISTANT_APPROVAL_ACCESS_ALWAYS_TITLE,
            s::ASSISTANT_APPROVAL_ACCESS_ALWAYS_DESCRIPTION.to_owned(),
        ),
        ApprovalKind::Website => (
            s::ASSISTANT_APPROVAL_NETWORK_ALWAYS_TITLE,
            s::ASSISTANT_APPROVAL_NETWORK_ALWAYS_DESCRIPTION.to_owned(),
        ),
    }
}

/// What the rule will cover: the command that runs, or the folder or site.
fn subject(confirm: &AlwaysConfirm, ui: &ApprovalUi, t: &Theme) -> Option<AnyElement> {
    let frame = || {
        div()
            .relative()
            .w_full()
            .min_w_0()
            .rounded(px(radius::PORTAL_RADIUS_SURFACE))
            .border_1()
            .border_color(t.border_edge())
            .debug_selector(|| "approval-always-subject".to_owned())
    };
    if confirm.card.facts.kind.is_schedule() {
        return None;
    }
    if !confirm.card.is_command() {
        return Some(
            frame()
                .child(render_target(&confirm.card, t))
                .into_any_element(),
        );
    }
    let command = confirm.card.facts.command.trim();
    if command.is_empty() {
        return None;
    }
    ui.dialog_scrollbar.set_revealed(true);
    let scroll = div()
        .id("approval-always-command")
        .w_full()
        .min_w_0()
        .max_h(px(COMMAND_MAX_HEIGHT_PX))
        .overflow_y_scroll()
        .restrict_scroll_to_axis()
        .track_scroll(&ui.dialog_scroll)
        .px(px(10.0))
        .py(px(6.0))
        .font_family(FONT_MONO)
        .font_weight(FontWeight::NORMAL)
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(px(16.5))
        .text_color(t.text_primary())
        .child(SharedString::from(command.to_owned()));
    let bar = render_overlay_scrollbar(&ui.dialog_scroll, &ui.dialog_scrollbar, t);
    Some(
        frame()
            .bg(t.token_color("ui-chat-surface-background", UI_CHAT_SURFACE_BACKGROUND))
            .child(scroll)
            .child(bar)
            .into_any_element(),
    )
}

fn footer_button(id: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .h(px(BUTTON_HEIGHT_PX))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .border_1()
        .font_weight(Theme::weight_semibold())
        .cursor_pointer()
}

/// Gives a drawn button its Tab stop, focus ring and click; `layout` places it.
fn dialog_button(
    id: &'static str,
    label: &'static str,
    (face, layout): (Stateful<Div>, Div),
    focus: &FocusHandle,
    action: Ua,
    t: &Theme,
    h: &ActionHandler,
) -> RevealBar {
    let face = face.on_click(on_click_action(h, act(action.clone())));
    let button = RevealButton::host(id, label, face, on_click_action(h, act(action)));
    RevealBar::new((ElementId::from(id), "bar"), id, layout, t)
        .always_shown()
        .button(button.focus(focus))
}

fn act(action: Ua) -> TranscriptAction {
    TranscriptAction::ApprovalUi(action)
}

fn footer(confirm: &AlwaysConfirm, t: &Theme, h: &ActionHandler) -> Div {
    let danger = t.token_color("portal-surface-danger-solid", PORTAL_SURFACE_DANGER_SOLID);
    let (hover, danger_hover) = (t.control_hover(), danger.opacity(0.9));
    let cancel = footer_button("approval-always-cancel")
        .px(px(15.0))
        .border_color(t.border_control())
        .bg(t.control())
        .text_size(px(font_size::PORTAL_TYPE_BODY_SIZE))
        .text_color(t.text_primary())
        .hover(move |st| st.bg(hover))
        .child(s::COMMON_CANCEL);
    let allow = footer_button("approval-always-allow")
        .px(px(9.0))
        .border_color(danger)
        .bg(danger)
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .text_color(t.token_color("portal-text-on-danger", PORTAL_TEXT_ON_DANGER))
        .hover(move |st| st.bg(danger_hover))
        .child(s::ASSISTANT_APPROVAL_ALWAYS_ALLOW);
    let place = || div().flex_none().flex();
    let focus = &confirm.focus;
    div()
        .flex()
        .justify_end()
        .gap(px(8.0))
        .pt(px(8.0))
        .child(dialog_button(
            "approval-always-cancel",
            s::COMMON_CANCEL,
            (cancel, place()),
            &focus.cancel,
            Ua::CancelAlways,
            t,
            h,
        ))
        .child(dialog_button(
            "approval-always-allow",
            s::ASSISTANT_APPROVAL_ALWAYS_ALLOW,
            (allow, place()),
            &focus.allow,
            Ua::ConfirmAlways(confirm.card.id.clone()),
            t,
            h,
        ))
}

fn close_button(confirm: &AlwaysConfirm, t: &Theme, h: &ActionHandler) -> RevealBar {
    let hover = t.control_hover();
    let face = div()
        .id("approval-always-close")
        .debug_selector(|| "approval-always-close".to_owned())
        .size(px(24.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .cursor_pointer()
        .hover(move |st| st.bg(hover))
        .child(icon(Icon::Close, 16.0, t.text_secondary()));
    let place = div().absolute().top(px(10.0)).right(px(10.0)).flex();
    dialog_button(
        "approval-always-close",
        s::COMMON_CLOSE,
        (face, place),
        &confirm.focus.close,
        Ua::CancelAlways,
        t,
        h,
    )
}

/// Renders the open confirmation over a scrim, or nothing when none is open.
pub fn render_always_dialog(
    ui: &ApprovalUi,
    t: &Theme,
    on_action: impl Fn(TranscriptAction, &mut Window, &mut App) + 'static,
) -> Vec<Deferred> {
    let handler: ActionHandler = Rc::new(on_action);
    let h = &handler;
    let Some(confirm) = &ui.confirm else {
        return Vec::new();
    };
    let (title, description) = copy(confirm);
    let header = div()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(
            div()
                .font_family(wings_ui::faces::display())
                .font_weight(FontWeight::NORMAL)
                .text_size(px(30.0))
                .line_height(px(33.0))
                .text_color(t.text_primary())
                .debug_selector(|| "approval-always-title".to_owned())
                // `letter-spacing: -1px`
                .child(TrackedDisplayText::new(title, -1.0)),
        )
        .child(
            div()
                .text_size(px(font_size::PORTAL_TYPE_BODY_SIZE))
                .line_height(px(19.6))
                .text_color(t.text_secondary())
                .child(SharedString::from(description)),
        );
    let card = div()
        .id("approval-always-dialog")
        .debug_selector(|| "approval-always-dialog".to_owned())
        .relative()
        .w_full()
        .max_w(px(DIALOG_WIDTH_PX))
        .flex()
        .flex_col()
        .gap(px(DIALOG_PAD_PX))
        .p(px(DIALOG_PAD_PX))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .bg(t.token_color("portal-surface-elevated", PORTAL_SURFACE_ELEVATED))
        .border_1()
        .border_color(t.border_edge())
        .shadow(t.shadow_floating())
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular())
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .child(header)
        .children(subject(confirm, ui, t))
        .child(footer(confirm, t, h))
        .child(close_button(confirm, t, h));
    let dismiss = Rc::clone(h);
    let backdrop = div()
        .id("approval-always-backdrop")
        .debug_selector(|| "approval-always-backdrop".to_owned())
        .absolute()
        .inset_0()
        .bg(t.scrim())
        .occlude()
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
            dismiss(act(Ua::CancelAlways), window, cx);
        });
    let sheet = div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .px(px(16.0))
        .child(card);
    vec![
        deferred_layer(backdrop, MODAL_BACKDROP),
        deferred_layer(sheet, MODAL_CONTENT),
    ]
}
