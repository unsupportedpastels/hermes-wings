//! Confirmation dialog for the panel's destructive actions.

use gpui::{
    AnyElement, Div, InteractiveElement, IntoElement, KeyDownEvent, MouseButton, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, Window, div,
};
use wings_i18n::files::discard_edits;
use wings_i18n::generated::strings as s;
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size as fs, line_height_px as lh, radius};
use wings_ui::Theme;
use wings_ui::controls::{ButtonSize, ButtonVariant, button};
use wings_ui::icon::icon;
use wings_ui::scale::px;
use wings_ui::z_order::{MODAL_BACKDROP, MODAL_CONTENT, deferred_layer};

use super::files::api::{Entry, display_text};
use super::files::edit::{DISCARD_LABEL, Leave};
use super::review::api::Mutation;
use super::{Cx, Scope, Ws, focus_handle, state};
use super::{files, review};

const CARD_WIDTH_PX: f32 = 400.0;
const TOP_OFFSET_PX: f32 = 120.0;

/// What happens once the user agrees.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    TrashFile(Entry),
    /// Discards one changed file, or every change when `None`.
    Revert(Option<String>),
    /// Gives up the edits of the file called `name`, then goes on.
    DropEdits {
        to: Leave,
        name: String,
    },
    /// Restarts the connected machine.
    Restart(Restart),
}

/// A restart, valid only for the machine it names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Restart {
    pub(crate) connection_id: String,
    pub(crate) machine: String,
    /// Every agent the machine's one gateway serves, when it serves several.
    pub(crate) shared: Vec<String>,
}

impl Action {
    const fn glyph(&self) -> Icon {
        match self {
            Self::TrashFile(_) => Icon::Trash,
            Self::Revert(_) | Self::DropEdits { .. } => Icon::Undo,
            Self::Restart(_) => Icon::Power,
        }
    }
    /// The machine the question is about.
    fn subject(&self) -> Option<SharedString> {
        match self {
            Self::Restart(restart) => Some(restart.machine.clone().into()),
            _ => None,
        }
    }
    fn copy(&self) -> (SharedString, SharedString, &'static str) {
        match self {
            Self::TrashFile(entry) => (
                format!("{} “{}”?", s::FILE_MENU_DELETE, entry.label()).into(),
                s::FILE_MENU_DELETE_BODY.into(),
                s::FILE_MENU_DELETE,
            ),
            Self::Revert(Some(file)) => (
                format!(
                    "{} “{}”?",
                    s::STATUS_STACK_CODING_REVERT,
                    display_text(file, 512)
                )
                .into(),
                s::STATUS_STACK_CODING_REVERT_CONFIRM.into(),
                s::STATUS_STACK_CODING_REVERT,
            ),
            Self::Revert(None) => (
                format!("{}?", s::STATUS_STACK_CODING_REVERT_ALL).into(),
                s::STATUS_STACK_CODING_REVERT_ALL_CONFIRM.into(),
                s::STATUS_STACK_CODING_REVERT_ALL,
            ),
            Self::DropEdits { name, .. } => (
                s::PREVIEW_UNSAVED_CHANGES.into(),
                discard_edits(name).into(),
                DISCARD_LABEL,
            ),
            Self::Restart(restart) if restart.shared.is_empty() => (
                s::SHELL_GATEWAY_MENU_RESTART_TITLE.into(),
                s::SHELL_GATEWAY_MENU_RESTART_BODY.into(),
                s::COMMAND_CENTER_RESTART_GATEWAY,
            ),
            Self::Restart(restart) => (
                s::COMMAND_CENTER_SHARED_GATEWAY_RESTART_TITLE.into(),
                wings_i18n::text(
                    "commandCenter.sharedGatewayRestartDescription",
                    &[("bots", &restart.shared.join(", "))],
                )
                .into(),
                s::COMMAND_CENTER_SHARED_GATEWAY_RESTART_CONFIRM,
            ),
        }
    }
}

/// An open question, valid only for the chat it was asked in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Confirm {
    action: Action,
    scope: Option<Scope>,
    review_serial: Option<u64>,
}

pub(crate) fn ask(ws: &mut Ws, action: Action, window: &mut Window, cx: &mut Cx<'_>) {
    let focus = focus_handle(ws, cx);
    window.focus(&focus, cx);
    let panel = state(ws);
    panel.confirm = Some(Confirm {
        review_serial: matches!(action, Action::Revert(_)).then_some(panel.review.serial),
        action,
        scope: panel.scope.clone(),
    });
    cx.notify();
}

/// Like [`ask`], for an action that comes without its window.
pub(crate) fn ask_from_anywhere(action: Action, cx: &mut Cx<'_>) {
    super::in_window(cx, move |ws, window, cx| ask(ws, action, window, cx));
}

/// Answers the open question. Agreeing after the chat changed does nothing.
pub(crate) fn answer(ws: &mut Ws, agreed: bool, cx: &mut Cx<'_>) {
    let panel = state(ws);
    let Some(confirm) = panel.confirm.take() else {
        return;
    };
    cx.notify();
    let bound = !matches!(confirm.action, Action::Restart(_));
    if !agreed
        || (bound && confirm.scope != panel.scope)
        || confirm
            .review_serial
            .is_some_and(|s| s != panel.review.serial)
    {
        return;
    }
    match confirm.action {
        Action::Restart(restart) => crate::machine_menu::restart(ws, &restart, cx),
        Action::TrashFile(entry) => files::trash(ws, entry, cx),
        Action::DropEdits { to, .. } => files::edit::drop_edits(ws, to, cx),
        Action::Revert(file) => review::mutate(ws, Mutation::Revert, file, cx),
    }
}

/// Routes keys while the dialog is open, returning `true` when it is.
pub(crate) fn handle_key(ws: &mut Ws, event: &KeyDownEvent, cx: &mut Cx<'_>) -> bool {
    if state(ws).confirm.is_none() {
        return false;
    }
    match event.keystroke.key.as_str() {
        "escape" => answer(ws, false, cx),
        "enter" if !event.is_held => answer(ws, true, cx),
        _ => {}
    }
    cx.stop_propagation();
    true
}

/// Mounts the open dialog over the whole window.
pub(crate) fn attach_confirm(ws: &Ws, root: Div, theme: &Theme, cx: &Cx<'_>) -> Div {
    let Some(confirm) = ws.browser_pane.tools.confirm.as_ref() else {
        return root;
    };
    let weak = cx.weak_entity();
    let reply = move |agreed: bool, cx: &mut gpui::App| {
        let _ = weak.update(cx, |ws, cx| answer(ws, agreed, cx));
    };
    let action = &confirm.action;
    let (glyph, copy) = (action.glyph(), action.copy());
    let (backdrop, sheet) = dialog(glyph, copy, action.subject(), theme, reply);
    root.child(backdrop)
        .child(deferred_layer(sheet, MODAL_CONTENT))
}

/// A question over the whole window: its backdrop, and its card for the caller to layer on top.
/// `machine` is what it is about, if that has to be said.
fn dialog(
    glyph: Icon,
    (title, body, label): (SharedString, SharedString, &'static str),
    machine: Option<SharedString>,
    theme: &Theme,
    reply: impl Fn(bool, &mut gpui::App) + Clone + 'static,
) -> (AnyElement, Div) {
    let (dismiss, cancel, accept) = (reply.clone(), reply.clone(), reply);
    let backdrop = div()
        .id("tool-confirm-backdrop")
        .absolute()
        .inset_0()
        .bg(theme.transparent())
        .occlude()
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            cx.stop_propagation();
            dismiss(false, cx);
        });
    let header = div()
        .flex()
        .items_center()
        .gap(px(8.0))
        .child(icon(glyph, 15.0, theme.text_danger()))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(px(fs::PORTAL_TYPE_SECTION_SIZE))
                .font_weight(Theme::weight_semibold())
                .child(title),
        );
    let actions = div()
        .flex()
        .justify_end()
        .gap(px(8.0))
        .child(
            button(
                "tool-confirm-cancel",
                s::COMMON_CANCEL,
                ButtonVariant::Secondary,
                ButtonSize::Sm,
                theme,
            )
            .debug_selector(|| "tool-confirm-cancel".to_owned())
            .on_click(move |_, _, cx| cancel(false, cx)),
        )
        .child(
            button(
                "tool-confirm-accept",
                label,
                ButtonVariant::DangerSolid,
                ButtonSize::Sm,
                theme,
            )
            .debug_selector(|| "tool-confirm-accept".to_owned())
            .on_click(move |_, _, cx| accept(true, cx)),
        );
    let card = div()
        .debug_selector(|| "tool-confirm".to_owned())
        .w_full()
        .max_w(px(CARD_WIDTH_PX))
        .p(px(16.0))
        .flex()
        .flex_col()
        .gap(px(12.0))
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular())
        .line_height(px(lh::PORTAL_SIDEBAR_ROW_LINE))
        .rounded(px(radius::PORTAL_RADIUS_FLOATING))
        .bg(theme.floating())
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .text_color(theme.text_primary())
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(header)
        .child(
            div()
                .text_size(px(fs::PORTAL_TYPE_META_SIZE))
                .text_color(theme.text_secondary())
                .child(body),
        )
        .children(machine.map(|machine| {
            div()
                .flex()
                .justify_between()
                .gap(px(12.0))
                .text_size(px(fs::PORTAL_TYPE_META_SIZE))
                .child(
                    div()
                        .text_color(theme.text_secondary())
                        .child(s::SHELL_GATEWAY_MENU_GATEWAY),
                )
                .child(div().min_w_0().truncate().child(machine))
        }))
        .child(actions);
    let sheet = div()
        .absolute()
        .inset_0()
        .flex()
        .justify_center()
        .items_start()
        .pt(px(TOP_OFFSET_PX))
        .px(px(16.0))
        .child(card);
    (
        deferred_layer(backdrop, MODAL_BACKDROP).into_any_element(),
        sheet,
    )
}
