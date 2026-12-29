//! Row of a message that plugins are still looking at.

use gpui::{
    Div, InteractiveElement, MouseButton, ParentElement, SharedString, Stateful,
    StatefulInteractiveElement, Styled, div,
};
use wings_i18n::generated::strings as s;
use wings_tokens::generated::{font_size as fs, line_height_px as lh, radius};
use wings_ui::Theme;
use wings_ui::scale::px;

use super::super::{ROW_MIN_H, SECTION_ICON_OPACITY, SECTION_LABEL_OPACITY, row_flex};
use super::{QueuedMessageItem, attachment_count_label, single_line_preview};
use crate::menus::model_picker::stop_mouse_down;
use crate::model::{ActionHandler, ComposerAction, ComposerState, on_click_action};

pub(super) fn is_waiting(state: &ComposerState, item: &QueuedMessageItem) -> bool {
    state.queue_ui.waiting.contains(&item.id)
}

/// The message, "Sending…", and a button that puts it back into the composer.
pub(super) fn render_waiting_row(
    idx: usize,
    item: &QueuedMessageItem,
    ui: &super::QueueUiState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let small = |ink| {
        div()
            .flex_none()
            .text_size(px(fs::PORTAL_TYPE_KEYCAP_SIZE))
            .font_weight(Theme::weight_medium())
            .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
            .text_color(ink)
    };
    let note = small(theme.text_muted().opacity(SECTION_ICON_OPACITY));
    let hover = theme.control_hover();
    let cancel = small(theme.badge_neutral_ink())
        .id(SharedString::from(format!("composer-waiting-cancel-{idx}")))
        .px(px(6.0))
        .py(px(1.0))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .bg(theme.badge_neutral_fill())
        .cursor_pointer()
        .hover(move |st| st.bg(hover))
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .on_click(on_click_action(
            handler,
            ComposerAction::RemoveQueuedMessage(item.id.clone()),
        ))
        .debug_selector(|| "composer-waiting-cancel".to_owned())
        .child(s::COMMON_CANCEL);
    let text = div()
        .flex_1()
        .min_w_0()
        .truncate()
        .text_size(px(fs::PORTAL_TYPE_CAPTION_SIZE))
        .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
        .text_color(theme.text_primary().opacity(SECTION_LABEL_OPACITY))
        .child(single_line_preview(&item.preview, item.attachment_count));
    let row = row_flex()
        .id(SharedString::from(format!("composer-waiting-{}", item.id)))
        .flex_none()
        .w_full()
        .min_w_0()
        .min_h(px(ROW_MIN_H))
        .gap(px(6.0))
        .px(px(6.0))
        .py(px(2.0))
        .debug_selector(|| "composer-waiting-row".to_owned());
    let Some((view, name)) = &ui.plugin_delay else {
        return row
            .child(text)
            .children(attachment_count_label(item.attachment_count))
            .child(note.child(s::BOTS_GROUP_SENDING))
            .child(cancel);
    };
    let skip = (ui.skip_plugins.as_deref() == Some(&item.id)).then(|| {
        small(theme.badge_neutral_ink())
            .id(SharedString::from(format!("composer-skip-{}", item.id)))
            .px(px(6.0))
            .py(px(1.0))
            .rounded(px(radius::PORTAL_RADIUS_CONTROL))
            .bg(theme.badge_neutral_fill())
            .cursor_pointer()
            .hover(move |st| st.bg(hover))
            .on_mouse_down(MouseButton::Left, stop_mouse_down)
            .on_click(on_click_action(
                handler,
                ComposerAction::SendWithoutPlugins(*view, item.id.clone()),
            ))
            .debug_selector(|| "composer-skip-plugins".to_owned())
            .child(wings_i18n::stop::SEND_WITHOUT_PLUGINS)
    });
    let summary = row_flex()
        .w_full()
        .child(text)
        .children(attachment_count_label(item.attachment_count));
    let reason = note
        .flex_1()
        .min_w_0()
        .truncate()
        .child(wings_i18n::stop::waiting_for_plugin(name));
    let actions = row_flex()
        .w_full()
        .gap(px(6.0))
        .child(reason)
        .children(skip)
        .child(cancel);
    row.flex_col().gap(px(2.0)).child(summary).child(actions)
}
