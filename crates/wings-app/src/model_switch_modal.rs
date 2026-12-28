//! "Switch to `<model>`?": the question the gateway asks before a costly, data-sharing or
//! large-context switch (Desktop `lib/guarded-model-switch.ts` on `ui/confirm-dialog.tsx`).
//!
//! It shows only in a window showing the chat that asks; elsewhere the chat is marked in the
//! sidebar and a notification names it. Closing it in any way keeps the current model.

use gpui::{
    BorrowAppContext, Context, Deferred, Div, FocusHandle, InteractiveElement, KeyDownEvent,
    MouseButton, ParentElement, SharedString, Stateful, StatefulInteractiveElement, Styled, Window,
    div,
};
use wings_i18n::generated::strings as s;
use wings_i18n::prompts as copy;
use wings_protocol::core::Client;
use wings_protocol::core::model_label::picker_provider_display_name;
use wings_protocol::core::model_switch::{ModelAnswer, ModelAsk, ModelNotice};
use wings_shell::model::{ToastItem, ToastTone};
use wings_tokens::generated::{font_size, radius};
use wings_ui::Theme;
use wings_ui::controls::{ButtonSize, ButtonVariant, button};
use wings_ui::focus::deferred_scrim_with_dismiss;
use wings_ui::scale::px;
use wings_ui::z_order::{MODAL_CONTENT, deferred_layer};

use super::chat_view;
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::notice_actions::COMMAND_PREFIX as NOTICE_PREFIX;
use crate::workspace::WingsWorkspace;
use crate::workspace_mutations::norm_profile;

type Ws = WingsWorkspace;

const DIALOG_WIDTH: f32 = 448.0;
const MESSAGE_MAX_HEIGHT: f32 = 320.0;
const LINE: f32 = 1.4;

/// The question on screen in one window.
#[derive(Default)]
pub(crate) struct ModelSwitchUi {
    open: Option<OpenAsk>,
}

struct OpenAsk {
    view: u64,
    token: String,
    title: SharedString,
    message: SharedString,
    keep: FocusHandle,
    switch: FocusHandle,
}

impl ModelSwitchUi {
    pub(super) fn is_open(&self) -> bool {
        self.open.is_some()
    }
}

/// The question's text, also used by its notification.
pub(crate) fn message(ask: &ModelAsk) -> &str {
    match ask.message.trim() {
        "" => s::DESKTOP_MODEL_SWITCH_CONFIRM_BODY,
        text => text,
    }
}

/// The notice of a provider's sign-in health uses the same id and command (`notice_actions`), so
/// the two are one toast.
const SIGN_IN: &str = "sign-in:";

fn toast_notice(ws: &mut Ws, notice: ModelNotice) {
    let Some(provider) = notice.sign_in else {
        let text = Some(notice.text).filter(|text| !text.is_empty());
        ws.push_toast(s::DESKTOP_MODEL_SWITCH_FAILED, text, ToastTone::Danger);
        return;
    };
    let owner = format!("{}:{provider}", norm_profile(&notice.profile));
    let id = format!("{NOTICE_PREFIX}{owner}");
    if ws.shell.toasts.iter().any(|t| t.id == id) {
        return;
    }
    let title = copy::sign_in_expired(picker_provider_display_name(&provider));
    let mut toast = ToastItem::new(id, title, ToastTone::Danger);
    if !provider.is_empty() {
        let command = format!("{NOTICE_PREFIX}{SIGN_IN}{owner}");
        toast = toast.with_action(s::SHELL_MODEL_MENU_POOL_UNAVAILABLE, command);
    }
    toast.message = Some(if notice.text.is_empty() {
        s::SHELL_MODEL_MENU_SESSION_EXPIRED_DETAIL.to_owned()
    } else {
        notice.text
    });
    ws.shell.push_toast(toast);
}

/// Opens, swaps or closes the question to match the client, and shows a failed switch once:
/// in the window showing its chat, or in the active window. `covered` by another dialog, the
/// question waits.
pub(super) fn sync(ws: &mut Ws, covered: bool, window: &mut Window, cx: &mut Context<Ws>) {
    if !cx.has_global::<Pcg>() {
        return;
    }
    let view = chat_view(ws, &cx.global::<Pcg>().0);
    let active = window.is_window_active();
    if view.is_some() || active {
        let notice = cx.update_global::<Pcg, _>(|g, _| {
            g.0.take_model_notice(if active { None } else { view })
        });
        if let Some(notice) = notice {
            toast_notice(ws, notice);
        }
    }
    let client: &Client = &cx.global::<Pcg>().0;
    let due = client
        .tabs
        .iter()
        .find(|t| Some(t.view_id) == view)
        .filter(|_| !covered)
        .and_then(|t| Some((t.view_id, t.pending_confirmation()?.clone())));
    let ui = &mut ws.live.secret_prompts.model;
    if let (Some(open), Some((view, ask))) = (&ui.open, &due)
        && open.view == *view
        && open.token == ask.token
    {
        if !open.keep.is_focused(window) && !open.switch.is_focused(window) {
            window.focus(&open.keep, cx);
        }
        return;
    }
    let closed = ui.open.take().is_some();
    if let Some((view, ask)) = due {
        let open = OpenAsk {
            view,
            title: copy::model_switch_title(&ask.target.model).into(),
            message: message(&ask).to_owned().into(),
            token: ask.token,
            keep: cx.focus_handle(),
            switch: cx.focus_handle(),
        };
        // A destructive confirm opens on the safe button: a stray Enter keeps the model.
        window.focus(&open.keep, cx);
        ui.open = Some(open);
    } else if closed && !covered {
        ws.restore_root_focus(Some(window), cx);
    }
}

/// Handles a key while the question is open. Switching chats still works.
pub(super) fn handle_key(
    ws: &mut Ws,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut Context<Ws>,
) -> bool {
    let Some(open) = &ws.live.secret_prompts.model.open else {
        return false;
    };
    let m = event.keystroke.modifiers;
    let key = event.keystroke.key.as_str();
    if m.control && matches!(key, "tab" | "pageup" | "pagedown") {
        return false;
    }
    let on_switch = open.switch.is_focused(window);
    match key {
        "escape" if !event.is_held => finish(ws, false, window, cx),
        "enter" | "space" if !event.is_held => finish(ws, on_switch, window, cx),
        "tab" | "left" | "right" => {
            let next = if on_switch { &open.keep } else { &open.switch };
            window.focus(next, cx);
            cx.stop_propagation();
        }
        _ => {}
    }
    true
}

fn finish(ws: &mut Ws, accept: bool, window: &mut Window, cx: &mut Context<Ws>) {
    let Some(open) = &ws.live.secret_prompts.model.open else {
        return;
    };
    cx.stop_propagation();
    let (view, token) = (open.view, open.token.clone());
    let answer = cx.update_global::<Pcg, _>(|g, _| g.0.answer_model_ask(view, &token, accept));
    match answer {
        ModelAnswer::Stale if accept => {
            ws.push_toast(
                s::DESKTOP_MODEL_SWITCH_STALE_NOTICE,
                None,
                ToastTone::Neutral,
            );
        }
        ModelAnswer::Offline => {
            let why = s::PROMPTS_GATEWAY_DISCONNECTED.to_owned();
            ws.push_toast(s::DESKTOP_MODEL_SWITCH_FAILED, Some(why), ToastTone::Danger);
        }
        ModelAnswer::Sent | ModelAnswer::Kept | ModelAnswer::Stale => {}
    }
    super::sync(ws, window, cx);
    ws.sync_live_after(window, cx);
    cx.notify();
}

/// One button of a question.
pub(crate) struct Choice<'a> {
    pub(crate) id: &'static str,
    pub(crate) label: &'static str,
    pub(crate) focus: &'a FocusHandle,
}

pub(crate) type Answer = fn(&mut Ws, bool, &mut Window, &mut Context<Ws>);

/// A question with a safe button and a red one, in the middle of the window.
pub(crate) fn question(
    id: &'static str,
    title: SharedString,
    message: SharedString,
    [keep, go]: [Choice<'_>; 2],
    answer: Answer,
    theme: &Theme,
    cx: &Context<Ws>,
) -> Stateful<Div> {
    let action = |choice: Choice<'_>, variant, accept: bool| {
        let id = choice.id;
        button(id, choice.label, variant, ButtonSize::Md, theme)
            .debug_selector(move || id.to_owned())
            .track_focus(choice.focus)
            .focus_visible(|el| el.border_1().border_color(theme.focus_ring()))
            .on_click(cx.listener(move |ws, _, window, cx| answer(ws, accept, window, cx)))
    };
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .w_full()
        .max_w(px(DIALOG_WIDTH))
        .p(px(16.0))
        .flex()
        .flex_col()
        .gap(px(12.0))
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular())
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .bg(theme.elevated())
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .font_family(wings_ui::faces::display())
                        .font_weight(Theme::weight_display())
                        .text_size(px(font_size::PORTAL_TYPE_DISPLAY_LG_SIZE))
                        .line_height(px(font_size::PORTAL_TYPE_DISPLAY_LG_SIZE * 1.1))
                        .text_color(theme.text_primary())
                        .child(title),
                )
                .child(
                    div()
                        .id("question-message")
                        .max_h(px(MESSAGE_MAX_HEIGHT))
                        .overflow_y_scroll()
                        .text_size(px(font_size::PORTAL_TYPE_UI_SIZE))
                        .line_height(px(font_size::PORTAL_TYPE_UI_SIZE * LINE))
                        .text_color(theme.text_tertiary())
                        .child(message),
                ),
        )
        .child(
            div()
                .flex()
                .justify_end()
                .gap(px(8.0))
                .pt(px(8.0))
                .child(action(keep, ButtonVariant::Secondary, false))
                .child(action(go, ButtonVariant::DangerSolid, true)),
        )
}

/// Lays a question over the window; a click beside it is a no.
pub(crate) fn over(
    root: Div,
    dialog: Stateful<Div>,
    answer: Answer,
    theme: &Theme,
    cx: &Context<Ws>,
) -> Div {
    let weak = cx.entity().downgrade();
    let scrim: Deferred = deferred_scrim_with_dismiss(theme, move |_, window, cx| {
        let _ = weak.update(cx, |ws, cx| answer(ws, false, window, cx));
    });
    let sheet = div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .p(px(16.0))
        .child(dialog);
    root.child(scrim)
        .child(deferred_layer(sheet, MODAL_CONTENT))
}

pub(super) fn attach(ws: &Ws, root: Div, theme: &Theme, cx: &Context<Ws>) -> Div {
    let Some(open) = &ws.live.secret_prompts.model.open else {
        return root;
    };
    let choices = [
        Choice {
            id: "model-switch-keep",
            label: s::DESKTOP_MODEL_SWITCH_KEEP_LABEL,
            focus: &open.keep,
        },
        Choice {
            id: "model-switch-confirm",
            label: s::DESKTOP_MODEL_SWITCH_CONFIRM_LABEL,
            focus: &open.switch,
        },
    ];
    let (title, message) = (open.title.clone(), open.message.clone());
    let dialog = question("model-switch", title, message, choices, finish, theme, cx);
    over(root, dialog, finish, theme, cx)
}

/// `(view, token)` of the question on screen.
#[cfg(test)]
pub(crate) fn shown(ws: &Ws) -> Option<(u64, &str)> {
    let open = ws.live.secret_prompts.model.open.as_ref()?;
    Some((open.view, open.token.as_str()))
}

#[cfg(test)]
#[path = "model_switch_modal_tests.rs"]
mod tests;
