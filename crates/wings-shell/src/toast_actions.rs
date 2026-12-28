//! The one or two buttons at the end of a toast row.
use crate::model::{ShellActionHandler, ToastItem};
use crate::tab_bar::build_toast_action_button;
use gpui::accesskit::Role;
use gpui::{
    Div, InteractiveElement, ParentElement, SharedString, Stateful, StatefulInteractiveElement,
    Styled, div,
};
use wings_ui::Theme;
use wings_ui::scale::px;

/// The toast's buttons in order, each as its own `(label, command)` view of the toast.
fn action_toasts(toast: &ToastItem) -> Vec<ToastItem> {
    let mut out = vec![toast.clone()];
    if let Some((label, command)) = &toast.second_action {
        out.push(toast.clone().with_action(label, command));
    }
    out
}

/// One button, keyed by its toast so reordering the stack keeps its hover state.
pub(crate) fn render_toast_action(
    index: usize,
    toast: &ToastItem,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Option<Stateful<Div>> {
    let mut btn = build_toast_action_button(index, toast, theme, on_action)?;
    let id = SharedString::from(format!("portal-toast-action-{index}-{}", toast.id));
    btn.interactivity().element_id = Some(id.into());
    let label = toast.action_label.clone().unwrap_or_default();
    Some(btn.role(Role::Button).aria_label(label).tab_index(0))
}

pub(crate) fn render_toast_actions(
    index: usize,
    toast: &ToastItem,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Option<Div> {
    let mut buttons = Vec::new();
    for (n, t) in action_toasts(toast).iter().enumerate() {
        let Some(mut btn) = render_toast_action(index, t, theme, on_action) else {
            continue;
        };
        if n > 0 {
            let id = SharedString::from(format!("portal-toast-action-{index}-{}-second", t.id));
            btn.interactivity().element_id = Some(id.into());
        }
        buttons.push(btn);
    }
    (!buttons.is_empty()).then(|| div().flex().flex_wrap().gap(px(6.0)).children(buttons))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ToastTone;

    #[test]
    fn a_second_action_adds_its_own_button_after_the_first() {
        let one = ToastItem::new("t", "T", ToastTone::Warning).with_action("Sign in", "a");
        assert_eq!(action_toasts(&one).len(), 1);
        let two = action_toasts(&one.with_second_action("Refresh", "b"));
        let labels: Vec<_> = two.iter().map(|t| t.action_label.as_deref()).collect();
        assert_eq!(labels, [Some("Sign in"), Some("Refresh")]);
        assert_eq!(two[1].action_command.as_deref(), Some("b"));
    }
}
