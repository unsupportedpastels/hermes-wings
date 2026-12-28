//! Native card for `::preview{file="…"}` directives.
//!
//! The card shows the referenced file and, when live frames are available and the file is HTML,
//! an explicit control to activate the widget. It never reads the file itself.

use gpui::{
    Div, ElementId, InteractiveElement, ParentElement, SharedString, StatefulInteractiveElement,
    Styled, div, prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, radius};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::scale::px;

use crate::directives::{TranscriptDirective, directive_frame_height, is_html_file, preview_file};
use crate::embed_state::{EmbedAction, dispatch_embed_action, live_frames_available};
use crate::hover::conversation_fill;
use crate::selection_text::selectable_inert;
use crate::url_embed_card::card_button;

/// Builds the activation request, or `None` when `directive` is not an HTML preview
/// or belongs to a group-chat message (whose previews are disabled).
pub fn preview_action(directive: &TranscriptDirective, key: &str) -> Option<EmbedAction> {
    if key.starts_with("group-msg-") {
        return None;
    }
    let file = preview_file(directive).filter(|f| is_html_file(f))?;
    let height = directive.attrs.get("height").map(String::as_str);
    Some(EmbedAction::ActivatePreview {
        key: key.to_owned(),
        file: file.to_owned(),
        initial_height: directive_frame_height(height),
    })
}

fn card_action(
    directive: &TranscriptDirective,
    message_id: &str,
    id_prefix: &str,
) -> Option<EmbedAction> {
    live_frames_available()
        .then(|| preview_action(directive, &format!("{message_id}:preview:{id_prefix}")))
        .flatten()
}

/// Renders the preview card for a claimed directive.
pub(crate) fn render_preview_card(
    directive: &TranscriptDirective,
    message_id: &str,
    id_prefix: &str,
    theme: &Theme,
) -> Div {
    let file = preview_file(directive).unwrap_or_default().to_owned();
    let action = card_action(directive, message_id, id_prefix);
    div()
        .flex()
        .items_center()
        .gap(px(10.0))
        .w_full()
        .min_w_0()
        .px(px(12.0))
        .py(px(8.0))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .bg(conversation_fill(theme))
        .border_1()
        .border_color(theme.border_hairline())
        .debug_selector(|| "transcript-preview-card".to_owned())
        .child(icon(Icon::FileText, 16.0, theme.text_secondary()))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
                        .text_color(theme.text_tertiary())
                        .child(strings::PREVIEW_TAB),
                )
                .child(selectable_inert(file)),
        )
        .when_some(action, |el, action| {
            let id = ElementId::Name(SharedString::from(format!("{id_prefix}-preview")));
            let label = Some(strings::PREVIEW_OPEN_PREVIEW);
            el.child(
                card_button(id, Icon::Play, label, theme).on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    dispatch_embed_action(action.clone(), window, cx);
                }),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::directives::directive_from_block;
    use crate::markdown::parse_markdown;

    fn directive(source: &str) -> TranscriptDirective {
        directive_from_block(&parse_markdown(source)[0]).expect("directive")
    }

    #[test]
    fn html_files_activate_with_a_clamped_height() {
        let d = directive("::preview{file=\"out/Chart.HTML\" height=\"9000\"}");
        assert_eq!(
            preview_action(&d, "k"),
            Some(EmbedAction::ActivatePreview {
                key: "k".into(),
                file: "out/Chart.HTML".into(),
                initial_height: Some(1200),
            })
        );
        let _ = render_preview_card(&d, "m", "p", &Theme::dark());
    }

    #[test]
    fn other_files_only_get_a_static_card() {
        let d = directive("::preview{file=\"notes.md\"}");
        assert_eq!(preview_action(&d, "k"), None);
        let _ = render_preview_card(&d, "m", "p", &Theme::light());
    }

    #[test]
    fn group_message_cards_omit_open_preview_even_when_live() {
        use crate::embed_state::set_embed_action_handler;
        use std::rc::Rc;

        let d = directive("::preview{file=\"chart.html\"}");
        set_embed_action_handler(Some(Rc::new(|_, _, _| {})));
        assert!(live_frames_available());
        assert_eq!(card_action(&d, "group-msg-r1-1", "group-msg-r1-1"), None);
        assert_eq!(preview_action(&d, "group-msg-r1-1:preview:p"), None);
        assert_eq!(
            card_action(&d, "m1", "p1"),
            Some(EmbedAction::ActivatePreview {
                key: "m1:preview:p1".into(),
                file: "chart.html".into(),
                initial_height: None,
            })
        );
        let _ = render_preview_card(&d, "group-msg-r1-1", "group-msg-r1-1", &Theme::dark());
        let _ = render_preview_card(&d, "m1", "p1", &Theme::dark());
        set_embed_action_handler(None);
    }
}
