//! The password, secret and vault dialogs an agent's request opens
//! (Desktop `components/prompt-overlays.tsx`).
//!
//! A chat's prompt shows only in a window showing that chat; until then the chat is marked
//! in the sidebar and a notification names it. Closing the dialog in any way refuses.

use gpui::{
    AnyElement, App, AppContext, BorrowAppContext, Context, Deferred, Div, Entity, FocusHandle,
    Focusable, InteractiveElement, IntoElement, KeyDownEvent, MouseButton, ParentElement,
    SharedString, Stateful, StatefulInteractiveElement, Styled, Subscription, Window, div,
    prelude::FluentBuilder,
};
use wings_i18n::generated::strings as s;
use wings_i18n::prompts as copy;
use wings_icons::generated::Icon;
use wings_protocol::core::Client;
use wings_protocol::core::secret_prompts::{SecretAnswer, SecretPrompt, SecretPromptKind as Kind};
use wings_protocol::secret::SecretText;
use wings_shell::model::{ToastItem, ToastTone};
use wings_tokens::generated::{font_size, radius};
use wings_ui::Theme;
use wings_ui::controls::{ButtonSize, ButtonVariant, button};
use wings_ui::focus::deferred_scrim_with_dismiss;
use wings_ui::icon::icon;
use wings_ui::scale::px;
use wings_ui::theme::FONT_MONO;
use wings_ui::z_order::{MODAL_CONTENT, deferred_layer};

use crate::agent_requests::{tips, tour};
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::helpers::displayed_tab;
use crate::secret_field::{SecretField, SecretFieldEdited};
use crate::workspace::{WingsWorkspace, draft_store::displayed_view_id};
use crate::workspace_actions::session_actions::connection_notice_glue::RECONNECT_NOW_CMD;
use crate::workspace_mutations::group_chat_glue::has_active_room;
use crate::{device_consent, device_page};

#[path = "close_tab_modal.rs"]
pub(crate) mod close_tab;
#[path = "model_switch_modal.rs"]
pub(crate) mod model_switch;

type Ws = WingsWorkspace;

const DIALOG_WIDTH: f32 = 512.0;
const COMMAND_MAX_HEIGHT: f32 = 192.0;
const LINE: f32 = 1.4;
const SEND_FAILED_TOAST: &str = "secret-prompt-send-failed";

/// The dialog on screen in one window. Dropping it wipes what was typed.
#[derive(Default)]
pub struct SecretPromptUi {
    open: Option<OpenPrompt>,
    /// The guarded model switch question. A password prompt covers it.
    model: model_switch::ModelSwitchUi,
    close: close_tab::CloseTabUi,
    /// A guided tour. Both dialogs cover it.
    pub(crate) tour: tour::TourUi,
    pub(crate) tips: tips::TipUi,
    /// Agents on this computer. Every dialog above covers its window.
    pub(crate) device: device_page::DeviceUi,
}

struct OpenPrompt {
    prompt: SecretPrompt,
    /// The address or username, for a login.
    identifier: Option<Entity<SecretField>>,
    value: Entity<SecretField>,
    cancel: FocusHandle,
    confirm: FocusHandle,
    /// Where focus returns when the dialog closes.
    opener: Option<FocusHandle>,
    _edits: Vec<Subscription>,
}

struct Copy {
    icon: Icon,
    title: SharedString,
    desc: SharedString,
    cancel: &'static str,
    confirm: &'static str,
    failed: &'static str,
}

fn copy_for(kind: &Kind) -> Copy {
    let sudo = |desc: &'static str| Copy {
        icon: Icon::Lock,
        title: s::PROMPTS_SUDO_TITLE.into(),
        desc: desc.into(),
        cancel: s::COMMON_CANCEL,
        confirm: s::COMMON_SEND,
        failed: s::PROMPTS_SUDO_SEND_FAILED,
    };
    let or = |text: &str, fallback: &'static str| -> SharedString {
        if text.is_empty() {
            fallback.into()
        } else {
            text.to_owned().into()
        }
    };
    match kind {
        Kind::Sudo { .. } => sudo(s::PROMPTS_SUDO_DESC),
        Kind::InstallSudo => sudo(s::PROMPTS_SUDO_INSTALL_DESC),
        Kind::Secret { env_var, prompt } => Copy {
            icon: Icon::Key,
            title: or(env_var, s::PROMPTS_SECRET_TITLE),
            desc: or(prompt, s::PROMPTS_SECRET_DESC),
            cancel: s::COMMON_CANCEL,
            confirm: s::COMMON_SEND,
            failed: s::PROMPTS_SECRET_SEND_FAILED,
        },
        Kind::VaultUnlock { name } => Copy {
            icon: Icon::Shield,
            title: copy::vault_unlock_title(name).into(),
            desc: copy::vault_unlock_desc(name).into(),
            cancel: s::PROMPTS_VAULT_UNLOCK_KEEP_LOCKED,
            confirm: s::PROMPTS_VAULT_UNLOCK_CONFIRM,
            failed: s::PROMPTS_VAULT_UNLOCK_SEND_FAILED,
        },
        Kind::VaultSave { origin, site } => Copy {
            icon: Icon::Shield,
            title: copy::vault_save_title(site).into(),
            desc: copy::vault_save_desc(origin).into(),
            cancel: s::PROMPTS_VAULT_SAVE_DECLINE,
            confirm: s::PROMPTS_VAULT_SAVE_CONFIRM,
            failed: s::PROMPTS_VAULT_SAVE_SEND_FAILED,
        },
        Kind::VaultCode { site } => Copy {
            icon: Icon::Shield,
            title: copy::vault_code_title(site).into(),
            desc: copy::vault_code_desc(site).into(),
            cancel: s::PROMPTS_VAULT_CODE_SKIP,
            confirm: s::PROMPTS_VAULT_CODE_CONFIRM,
            failed: s::PROMPTS_VAULT_CODE_SEND_FAILED,
        },
    }
}

/// A notification's text for the prompt (Desktop `notifyInput`).
pub(crate) fn notice(kind: &Kind) -> String {
    match kind {
        Kind::Sudo { .. } => s::NOTIFICATIONS_NATIVE_INPUT_BODY.to_owned(),
        Kind::InstallSudo => s::PROMPTS_SUDO_INSTALL_DESC.to_owned(),
        Kind::Secret { env_var, prompt } => [prompt, env_var]
            .into_iter()
            .find(|text| !text.is_empty())
            .map_or(s::NOTIFICATIONS_NATIVE_INPUT_BODY, String::as_str)
            .to_owned(),
        kind => copy_for(kind).title.to_string(),
    }
}

impl SecretPromptUi {
    pub(crate) fn is_open(&self) -> bool {
        self.open.is_some()
            || self.model.is_open()
            || self.close.is_open()
            || self.tour.is_open()
            || self.device.is_open()
    }

    pub(crate) fn tour_is_open(&self) -> bool {
        self.tour.is_open()
    }
}

impl OpenPrompt {
    fn new(prompt: SecretPrompt, window: &Window, cx: &mut Context<Ws>) -> Self {
        let placeholder: SharedString = match &prompt.kind {
            Kind::Sudo { .. } | Kind::InstallSudo => s::PROMPTS_SUDO_PLACEHOLDER.into(),
            Kind::Secret { env_var, .. } if !env_var.is_empty() => env_var.clone().into(),
            Kind::Secret { .. } => s::PROMPTS_SECRET_PLACEHOLDER.into(),
            Kind::VaultUnlock { .. } => s::PROMPTS_VAULT_UNLOCK_PLACEHOLDER.into(),
            Kind::VaultSave { .. } => "".into(),
            Kind::VaultCode { .. } => copy::VAULT_CODE_PLACEHOLDER.into(),
        };
        // Desktop shows a one-time code as typed: a typo must be visible.
        let masked = !matches!(prompt.kind, Kind::VaultCode { .. });
        let value = cx.new(|cx| SecretField::new("secret-prompt-value", placeholder, masked, cx));
        let identifier = matches!(prompt.kind, Kind::VaultSave { .. }).then(|| {
            let hint = s::PROMPTS_VAULT_SAVE_IDENTIFIER_PLACEHOLDER;
            cx.new(|cx| SecretField::new("secret-prompt-identifier", hint, false, cx))
        });
        let edits = [Some(&value), identifier.as_ref()]
            .into_iter()
            .flatten()
            .map(|field| cx.subscribe(field, |_, _, _: &SecretFieldEdited, cx| cx.notify()))
            .collect();
        Self {
            prompt,
            identifier,
            value,
            cancel: cx.focus_handle(),
            confirm: cx.focus_handle(),
            opener: window.focused(cx),
            _edits: edits,
        }
    }

    /// Tab order.
    fn stops(&self, cx: &App) -> Vec<FocusHandle> {
        let fields = [self.identifier.as_ref(), Some(&self.value)];
        let mut out: Vec<_> = fields
            .into_iter()
            .flatten()
            .map(|field| field.focus_handle(cx))
            .collect();
        out.push(self.cancel.clone());
        if self.can_send(cx) {
            out.push(self.confirm.clone());
        }
        out
    }

    fn can_send(&self, cx: &App) -> bool {
        let value = self.value.read(cx).text();
        match self.prompt.kind {
            // Desktop sends an empty sudo password: the refusal Cancel sends.
            Kind::Sudo { .. } | Kind::InstallSudo => true,
            Kind::VaultCode { .. } => value.expose().chars().any(in_code),
            Kind::VaultSave { .. } => {
                let named = self
                    .identifier
                    .as_ref()
                    .is_some_and(|field| !field.read(cx).text().expose().trim().is_empty());
                named && !value.is_empty()
            }
            Kind::Secret { .. } | Kind::VaultUnlock { .. } => !value.is_empty(),
        }
    }
}

/// Desktop's `code.replace(/[\s-]/g, '')`.
fn in_code(c: char) -> bool {
    !c.is_whitespace() && c != '-'
}

/// The chat this window shows. Another page or a group room hides it.
pub(crate) fn chat_view(ws: &Ws, client: &Client) -> Option<u64> {
    let in_chat = ws.shell.active_nav.is_native() && !has_active_room(ws);
    in_chat
        .then(|| displayed_tab(client, displayed_view_id(ws)).map(|tab| tab.view_id))
        .flatten()
}

/// Matches both dialogs to the client. Runs before each render.
pub(crate) fn sync(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    sync_secret(ws, window, cx);
    let covered = ws.live.secret_prompts.open.is_some();
    if covered && ws.workspace.composer.open_menu == wings_composer::model::ComposerMenu::Voice {
        ws.workspace.composer.open_menu = wings_composer::model::ComposerMenu::None;
    }
    model_switch::sync(ws, covered, window, cx);
    tour::sync(ws, window, cx);
    device_consent::sync(ws, cx);
    crate::plugin_host::place_notice(ws, cx);
    tips::sync(ws, window, cx);
    crate::announcements::sync(ws, cx);
}

/// Opens, swaps or closes the dialog to match the client. A prompt that belongs to no chat
/// shows on every page.
fn sync_secret(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    let next = cx
        .try_global::<Pcg>()
        .and_then(|g| g.0.secret_prompt_for(chat_view(ws, &g.0)).cloned());
    // An asynchronous question can arrive underneath a higher-priority viewer.
    // Keep its answer pending without taking focus or typing behind that layer.
    let covered = crate::menu_gate::any_workspace_surface(ws, crate::menu_gate::OVER_QUESTION);
    let ui = &mut ws.live.secret_prompts;
    let shown = ui.open.as_ref().map(|open| &open.prompt.key);
    if shown == next.as_ref().map(|p| &p.key) {
        // A dialog keeps focus, as Desktop's does.
        if !covered
            && let Some(open) = &ui.open
            && !open.stops(cx).iter().any(|stop| stop.is_focused(window))
        {
            window.focus(&open.value.focus_handle(cx), cx);
        }
        return;
    }
    let opener = ui.open.take().and_then(|open| open.opener);
    if let Some(prompt) = next {
        crate::menu_gate::remember_dialog_opener(ws, Some(window), cx);
        let mut open = OpenPrompt::new(prompt, window, cx);
        // One dialog followed another: go back to where the first one opened.
        open.opener = opener.or(open.opener);
        if !covered {
            window.focus(&open.stops(cx)[0], cx);
        }
        ws.live.secret_prompts.open = Some(open);
    } else {
        let _ = opener;
        crate::menu_gate::restore_dialog_opener(ws, Some(window), cx);
    }
}

/// Handles a key while the dialog is open. Everything but switching chats stays with it.
pub(crate) fn handle_key(
    ws: &mut Ws,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut Context<Ws>,
) -> bool {
    let Some(open) = &ws.live.secret_prompts.open else {
        return model_switch::handle_key(ws, event, window, cx)
            || close_tab::handle_key(ws, event, window, cx)
            || tour::handle_key(ws, event, window, cx)
            || device_page::handle_key(ws, event, window, cx);
    };
    if crate::menu_gate::any_workspace_surface(ws, crate::menu_gate::OVER_QUESTION) {
        return false;
    }
    let m = event.keystroke.modifiers;
    let key = event.keystroke.key.as_str();
    if m.control && matches!(key, "tab" | "pageup" | "pagedown") {
        return false;
    }
    match key {
        "escape" if !event.is_held => finish(ws, false, window, cx),
        "enter" if !event.is_held => {
            let refuse = open.cancel.is_focused(window);
            finish(ws, !refuse, window, cx);
        }
        "tab" => {
            let stops = open.stops(cx);
            let at = stops.iter().position(|stop| stop.is_focused(window));
            let step = if m.shift { stops.len() - 1 } else { 1 };
            let next = at.map_or(0, |at| (at + step) % stops.len());
            window.focus(&stops[next], cx);
            cx.stop_propagation();
        }
        _ => {}
    }
    true
}

/// Sends the answer, or the empty refusal, and closes the dialog unless it could not be sent.
fn finish(ws: &mut Ws, send: bool, window: &mut Window, cx: &mut Context<Ws>) {
    let Some(open) = &ws.live.secret_prompts.open else {
        return;
    };
    if send && !open.can_send(cx) {
        return;
    }
    cx.stop_propagation();
    let (key, kind) = (open.prompt.key.clone(), open.prompt.kind.clone());
    let (value, identifier) = (open.value.clone(), open.identifier.clone());
    let answer = |answer: &mut SecretText, cx: &mut Context<Ws>| {
        cx.update_global::<Pcg, _>(|g, _| g.0.answer_secret_prompt(&key, answer))
    };
    let typed = send && !value.read(cx).text().is_empty();
    let outcome = match &kind {
        _ if !send => answer(&mut SecretText::default(), cx),
        Kind::VaultCode { .. } => {
            let text = value.read(cx).text().expose();
            let mut code = String::with_capacity(text.len());
            code.extend(text.chars().filter(|c| in_code(*c)));
            answer(&mut SecretText::from(code), cx)
        }
        Kind::VaultSave { .. } => {
            let name = identifier.as_ref().map(|field| field.read(cx).text());
            let name = name.map_or("", |text| text.expose().trim());
            let mut login = SecretText::login(name, value.read(cx).text());
            answer(&mut login, cx)
        }
        _ => value.update(cx, |field, cx| {
            cx.update_global::<Pcg, _>(|g, _| g.0.answer_secret_prompt(&key, field.text_mut()))
        }),
    };
    let sudo = matches!(kind, Kind::Sudo { .. } | Kind::InstallSudo);
    let failed = copy_for(&kind).failed;
    match outcome {
        SecretAnswer::Offline => {
            // Desktop's vault dialogs forget the value after every attempt.
            if !sudo && !matches!(kind, Kind::Secret { .. }) {
                for field in [Some(value), identifier].into_iter().flatten() {
                    field.update(cx, SecretField::clear);
                }
            }
            let toast =
                ToastItem::new(SEND_FAILED_TOAST, failed, ToastTone::Danger).about_question();
            let toast = toast.with_action(s::PROMPTS_RECONNECT, RECONNECT_NOW_CMD);
            ws.shell.push_toast(ToastItem {
                message: Some(s::PROMPTS_GATEWAY_DISCONNECTED.to_owned()),
                ..toast
            });
        }
        SecretAnswer::Closed if sudo && typed => {
            let why = s::PROMPTS_SUDO_REQUEST_CLOSED.to_owned();
            ws.push_toast(failed, Some(why), ToastTone::Danger);
        }
        SecretAnswer::Closed | SecretAnswer::Sent => {}
    }
    sync(ws, window, cx);
    ws.sync_live_after(window, cx);
    cx.notify();
}

fn field_label(label: &'static str, theme: &Theme) -> Div {
    div()
        .text_size(px(font_size::PORTAL_TYPE_BODY_SIZE))
        .line_height(px(font_size::PORTAL_TYPE_BODY_SIZE * LINE))
        .font_weight(Theme::weight_medium())
        .text_color(theme.text_primary())
        .child(label)
}

fn labeled(label: &'static str, control: impl IntoElement, theme: &Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(field_label(label, theme))
        .child(control)
}

fn note(text: impl Into<SharedString>, theme: &Theme) -> Div {
    div()
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(px(font_size::PORTAL_TYPE_META_SIZE * LINE))
        .text_color(theme.text_secondary())
        .child(text.into())
}

fn command_view(command: &str, theme: &Theme) -> AnyElement {
    if command.trim().is_empty() {
        return note(s::PROMPTS_SUDO_COMMAND_UNAVAILABLE, theme).into_any_element();
    }
    let view = div()
        .id("secret-prompt-command")
        .debug_selector(|| "secret-prompt-command".to_owned())
        .max_h(px(COMMAND_MAX_HEIGHT))
        .overflow_y_scroll()
        .px(px(10.0))
        .py(px(6.0))
        .rounded(px(radius::PORTAL_RADIUS_FLOATING))
        .border_1()
        .border_color(theme.border_hairline())
        .font_family(FONT_MONO)
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(px(font_size::PORTAL_TYPE_META_SIZE * 1.5))
        .text_color(theme.text_primary())
        .child(SharedString::from(command.to_owned()));
    labeled(s::ASSISTANT_APPROVAL_COMMAND, view, theme).into_any_element()
}

fn body(open: &OpenPrompt, theme: &Theme) -> Vec<AnyElement> {
    let value = open.value.clone();
    match &open.prompt.kind {
        Kind::Sudo { command } => vec![command_view(command, theme), value.into_any_element()],
        Kind::InstallSudo => vec![command_view("", theme), value.into_any_element()],
        Kind::Secret { .. } | Kind::VaultUnlock { .. } => vec![value.into_any_element()],
        Kind::VaultSave { .. } => {
            let mut out = Vec::with_capacity(3);
            if let Some(field) = open.identifier.clone() {
                let label = s::PROMPTS_VAULT_SAVE_IDENTIFIER_LABEL;
                out.push(labeled(label, field, theme).into_any_element());
            }
            let label = s::PROMPTS_VAULT_SAVE_PASSWORD_PLACEHOLDER;
            out.push(labeled(label, value, theme).into_any_element());
            out.push(note(s::PROMPTS_VAULT_SAVE_FOOTNOTE, theme).into_any_element());
            out
        }
        Kind::VaultCode { .. } => vec![
            labeled(s::PROMPTS_VAULT_CODE_LABEL, value, theme).into_any_element(),
            note(s::PROMPTS_VAULT_CODE_FOOTNOTE, theme).into_any_element(),
        ],
    }
}

fn dialog(open: &OpenPrompt, theme: &Theme, cx: &Context<Ws>) -> Stateful<Div> {
    let text = copy_for(&open.prompt.kind);
    let header = div()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_none()
                        .child(icon(text.icon, 16.0, theme.text_brand())),
                )
                .child(
                    div()
                        .debug_selector(|| "secret-prompt-title".to_owned())
                        .min_w_0()
                        .font_family(wings_ui::faces::display())
                        .font_weight(Theme::weight_display())
                        .text_size(px(font_size::PORTAL_TYPE_DISPLAY_LG_SIZE))
                        .line_height(px(font_size::PORTAL_TYPE_DISPLAY_LG_SIZE * 1.1))
                        .text_color(theme.text_primary())
                        .child(text.title),
                ),
        )
        .child(
            div()
                .text_size(px(font_size::PORTAL_TYPE_UI_SIZE))
                .line_height(px(font_size::PORTAL_TYPE_UI_SIZE * LINE))
                .text_color(theme.text_tertiary())
                .child(text.desc),
        );
    let action =
        |id: &'static str, label, variant, focus: &FocusHandle, enabled: bool, send: bool| {
            button(id, label, variant, ButtonSize::Md, theme)
                .debug_selector(move || id.to_owned())
                .track_focus(focus)
                .focus_visible(|el| el.border_1().border_color(theme.focus_ring()))
                .when(!enabled, |el| el.opacity(0.5))
                .on_click(cx.listener(move |ws, _, window, cx| finish(ws, send, window, cx)))
        };
    let footer = div()
        .flex()
        .justify_end()
        .gap(px(8.0))
        .pt(px(8.0))
        .child(action(
            "secret-prompt-cancel",
            text.cancel,
            ButtonVariant::Ghost,
            &open.cancel,
            true,
            false,
        ))
        .child(action(
            "secret-prompt-confirm",
            text.confirm,
            ButtonVariant::Primary,
            &open.confirm,
            open.can_send(cx),
            true,
        ));
    div()
        .id("secret-prompt")
        .debug_selector(|| "secret-prompt".to_owned())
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
        .child(header)
        .children(body(open, theme))
        .child(footer)
}

/// Draws the open dialog above `root`.
pub(crate) fn attach(ws: &Ws, root: Div, theme: &Theme, cx: &Context<Ws>) -> Div {
    let root = crate::announcements::attach(ws, root);
    let root = crate::free_tier_check::attach(ws, root, theme, cx);
    let Some(open) = &ws.live.secret_prompts.open else {
        if ws.live.secret_prompts.model.is_open() {
            return model_switch::attach(ws, root, theme, cx);
        }
        if ws.live.secret_prompts.close.is_open() {
            return close_tab::attach(ws, root, theme, cx);
        }
        let root = device_page::attach(ws, root, theme, cx);
        let root = tips::attach(ws, root, theme, cx);
        return tour::attach(ws, root, theme, cx);
    };
    let weak = cx.entity().downgrade();
    let scrim: Deferred = deferred_scrim_with_dismiss(theme, move |_, window, cx| {
        let _ = weak.update(cx, |ws, cx| finish(ws, false, window, cx));
    });
    let sheet = div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .p(px(16.0))
        .child(dialog(open, theme, cx));
    root.child(scrim)
        .child(deferred_layer(sheet, MODAL_CONTENT))
}

/// The key of the dialog on screen.
#[cfg(test)]
pub(crate) fn shown(ws: &Ws) -> Option<&wings_protocol::core::secret_prompts::SecretPromptKey> {
    ws.live
        .secret_prompts
        .open
        .as_ref()
        .map(|open| &open.prompt.key)
}

#[cfg(test)]
#[path = "secret_prompt_modal_tests.rs"]
pub(crate) mod tests;
