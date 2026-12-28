//! The amber chip under the message box while approvals are off
//! (`portal-composer-below-card.tsx`). Only Simple mode has it: its status bar rests closed.

use gpui::{
    Div, InteractiveElement, MouseButton, ParentElement, StatefulInteractiveElement, Styled, div,
};
use wings_i18n::templates;
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, radius};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::scale::px;

use crate::menus::model_picker::stop_mouse_down;
use crate::model::{ActionHandler, ComposerAction, ComposerState, on_click_action};
use crate::names::Named;

/// "Will send to …" over the message box while agents switch (`send-target-hint.tsx`).
pub(crate) fn wrap_send_target(root: Div, state: &ComposerState, theme: &Theme) -> Div {
    let Some(agent) = &state.status_ui.send_target else {
        return root;
    };
    let ink = theme.text_secondary();
    let letter = agent.chars().next().unwrap_or_default().to_uppercase();
    let glyph = div()
        .flex_none()
        .size(px(14.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(radius::RADIUS_SM))
        .bg(ink.opacity(0.16))
        .text_size(px(9.0))
        .child(letter.to_string());
    let pill = div()
        .debug_selector(|| "composer-send-target".to_owned())
        .flex()
        .flex_none()
        .h(px(crate::view::CONTROL_SIZE_PX))
        .items_center()
        .gap(px(6.0))
        .px(px(10.0))
        .rounded_full()
        .border_1()
        .border_color(theme.border_control().opacity(0.65))
        .bg(theme.composer_fill())
        .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
        .text_color(ink)
        .child(glyph)
        .child(templates::will_send_to(agent));
    let line = div().flex().px(px(5.0)).pb(px(6.0)).child(pill);
    div().w_full().flex().flex_col().child(line).child(root)
}

pub(crate) fn wrap(
    root: Div,
    state: &ComposerState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let Some(label) = &state.approvals_warning else {
        return root;
    };
    let amber = theme.status_warning();
    let chip = div()
        .id("composer-approvals-off")
        .debug_selector(|| "composer-approvals-off".to_owned())
        .h(px(28.0))
        .px(px(8.0))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(4.0))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .bg(amber.opacity(0.12))
        .hover(move |s| s.bg(amber.opacity(0.2)))
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(amber)
        .cursor_pointer()
        .button_name(label.clone(), true, theme)
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .on_click(on_click_action(
            handler,
            ComposerAction::OpenApprovalSettings,
        ))
        .child(icon(Icon::Warning, 12.0, amber))
        .child(label.clone());
    let line = div()
        .pt(px(6.0))
        .px(px(2.0))
        .flex()
        .justify_end()
        .child(chip);
    div().w_full().flex().flex_col().child(root).child(line)
}
