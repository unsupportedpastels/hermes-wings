//! "Restored your unsent message" over the text (`restored-draft-notice.tsx`).

use gpui::accesskit::Role;
use gpui::{
    Div, InteractiveElement, ParentElement, Stateful, StatefulInteractiveElement, Styled, div,
};
use wings_i18n::generated::strings as s;
use wings_tokens::generated::{colors, radius};
use wings_ui::Theme;
use wings_ui::scale::px;

use crate::menus::model_picker::stop_mouse_down;
use crate::model::{ActionHandler, ComposerAction, StatusAction, on_click_action};
use crate::names::Named;

pub(crate) fn wrap(body: Div, theme: &Theme, handler: &ActionHandler) -> Div {
    let hover = theme.control_hover();
    let button = |id: &'static str, label: &'static str, undo: bool| -> Stateful<Div> {
        let name = if undo { label } else { s::COMMON_CLOSE };
        let action = ComposerAction::Status(StatusAction::RestoredDraft { undo });
        div()
            .id(id)
            .debug_selector(move || id.to_owned())
            .h(px(24.0))
            .px(px(8.0))
            .flex()
            .flex_none()
            .items_center()
            .rounded(px(radius::RADIUS_MD))
            .text_size(px(10.9))
            .font_weight(Theme::weight_semibold())
            .text_color(theme.text_secondary())
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .button_name(name, true, theme)
            .on_mouse_down(gpui::MouseButton::Left, stop_mouse_down)
            .on_click(on_click_action(handler, action))
            .child(label)
    };
    let accent = theme.token_color("color-accent", colors::COLOR_ACCENT);
    let notice = div()
        .id("composer-restored-draft")
        .debug_selector(|| "composer-restored-draft".to_owned())
        .role(Role::Status)
        .aria_label(s::COMPOSER_RESTORED_DRAFT_NOTICE)
        .flex()
        .flex_none()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .px(px(8.0))
        .py(px(4.0))
        .rounded(px(radius::RADIUS_LG))
        .border_1()
        .border_color(theme.focus_ring().opacity(0.32))
        .bg(accent.opacity(0.18))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(px(11.2))
                .text_color(theme.text_muted().opacity(0.88))
                .child(s::COMPOSER_RESTORED_DRAFT_NOTICE),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(4.0))
                .child(button(
                    "composer-restored-undo",
                    s::COMPOSER_RESTORED_DRAFT_UNDO,
                    true,
                ))
                .child(button("composer-restored-close", "×", false)),
        );
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(notice)
        .child(body)
}
