use std::rc::Rc;

use wings_ui::Theme;

use crate::model::{
    ActionHandler, ComposerAction, ComposerState, QueuedMessageItem, record_click_actions,
};

use super::render_queue_section;

fn noop_handler() -> ActionHandler {
    Rc::new(|_, _, _| {})
}

#[test]
fn q7_optimistic_row_disables_dismiss_click_while_confirmed_row_keeps_it() {
    let theme = Theme::dark();
    let handler = noop_handler();
    let confirmed = QueuedMessageItem {
        id: "adm-1".into(),
        preview: "Confirmed".into(),
        is_server_owned: true,
        is_optimistic: false,
        ..QueuedMessageItem::default()
    };
    let optimistic = QueuedMessageItem {
        id: "sub-pending".into(),
        preview: "In flight".into(),
        is_server_owned: true,
        is_optimistic: true,
        ..QueuedMessageItem::default()
    };
    let state = ComposerState {
        busy: true,
        queue_expanded: true,
        queued_messages: vec![confirmed, optimistic],
        ..ComposerState::default()
    };
    let (_, acts) = record_click_actions(|| render_queue_section(&state, 160.0, &theme, &handler));
    assert!(acts.contains(&ComposerAction::RemoveQueuedMessage("adm-1".into())));
    assert!(!acts.contains(&ComposerAction::RemoveQueuedMessage("sub-pending".into())));
}

#[test]
fn automatic_queued_row_uses_robot_muted_tone_note_and_header_count() {
    use super::{
        ROW_MUTED_ALPHA, queue_header_label, queue_row_icon, queue_row_tone, render_queue_row,
    };
    use crate::status_stack::rows::RowText;
    use gpui::IntoElement;
    use wings_icons::generated::Icon;

    let mine = QueuedMessageItem {
        id: "mine".into(),
        preview: "my follow-up".into(),
        ..QueuedMessageItem::default()
    };
    let wake = QueuedMessageItem {
        id: "wake".into(),
        preview: "[Background process proc_1 heartbeat]".into(),
        automatic: true,
        ..QueuedMessageItem::default()
    };
    assert_eq!(queue_row_icon(&mine), Icon::Chats);
    assert_eq!(queue_row_icon(&wake), Icon::Robot);
    assert_eq!(queue_header_label(2, 0, false), "2 Queued");
    assert_eq!(
        queue_header_label(2, 1, false),
        "2 Queued \u{b7} 1 automatic"
    );
    assert_eq!(
        queue_header_label(2, 1, true),
        "2 Queued \u{2014} paused \u{b7} 1 automatic"
    );

    let handler = noop_handler();
    for theme in [Theme::dark(), Theme::light()] {
        assert_eq!(
            queue_row_tone(&mine, &theme).color,
            RowText::normal(&theme).color
        );
        assert_eq!(
            queue_row_tone(&wake, &theme).color,
            theme.text_muted().opacity(ROW_MUTED_ALPHA)
        );
        let _ = render_queue_row(0, &mine, true, false, &theme, &handler).into_any_element();
        let _ = render_queue_row(1, &wake, true, false, &theme, &handler).into_any_element();
    }
}
