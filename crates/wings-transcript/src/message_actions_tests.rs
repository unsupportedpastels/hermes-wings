//! Hover bar layout and wiring tests.
use std::rc::Rc;

use gpui::{CursorStyle, ElementId, IntoElement, Styled, Visibility, px};
use wings_icons::generated::Icon;
use wings_ui::Theme;
use wings_ui::theme::FONT_BODY;
use wings_ui::tooltip::tooltip_surface;

use super::{
    ASSISTANT_ACTION_BAR_HEIGHT_PX, build_assistant_action_button, render_assistant_hover_actions,
    render_user_hover_actions, render_user_hover_actions_for_message, reply_action_for,
};
use crate::model::{
    ActionHandler, MessageRole, ReplyTo, ReplyToAuthor, TranscriptAction, TranscriptMessage,
};

#[test]
fn tooltip_uses_body_font_and_action_buttons_set_pointer_cursor() {
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    for theme in [Theme::dark(), Theme::light()] {
        let mut tip = tooltip_surface("Copy", &theme);
        assert_eq!(tip.style().text.font_family.as_deref(), Some(FONT_BODY));
        assert_eq!(tip.style().text.font_weight, Some(Theme::weight_regular()));
        let _ = tip.into_any_element();

        let mut btn = build_assistant_action_button(
            "act-branch".into(),
            Icon::GitBranch,
            "Branch",
            TranscriptAction::BranchFrom("m1".into()),
            &theme,
            &handler,
        );
        assert_eq!(btn.style().mouse_cursor, Some(CursorStyle::PointingHand));
        let _ = btn.into_any_element();
    }
}

#[test]
fn hover_action_bars_are_invisible_at_rest_with_stable_ids() {
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let name = |s: &str| ElementId::Name(s.to_owned().into());
    let mut msg = TranscriptMessage {
        id: "a1".into(),
        role: MessageRole::Assistant,
        content: "Settled reply.".into(),
        ..TranscriptMessage::default()
    };
    let h = ASSISTANT_ACTION_BAR_HEIGHT_PX;
    for theme in [Theme::dark(), Theme::light()] {
        for branch in [None, Some("main".to_owned())] {
            msg.branch_label = branch;
            let mut bar = render_assistant_hover_actions(
                "msg-a1",
                &msg,
                "msg-a1-msg-group".into(),
                &theme,
                &handler,
            );
            assert_eq!(bar.element_id(), &name("msg-a1-actions"));
            let s = bar.style();
            assert_eq!(s.visibility, Some(Visibility::Hidden));
            assert_eq!(
                (s.size.height, s.margin.bottom),
                (Some(px(h).into()), Some(px(-h).into()))
            );
            let _ = bar.into_any_element();
        }
        let bar2 = render_assistant_hover_actions(
            "msg-a2",
            &msg,
            "msg-a2-msg-group".into(),
            &theme,
            &handler,
        );
        assert_eq!(bar2.element_id(), &name("msg-a2-actions"));
        let _ = bar2.into_any_element();

        for prefix in ["msg-u1", "sticky-msg-u1-0"] {
            let mut ubar = render_user_hover_actions(prefix, "hi", &theme, &handler);
            let want = format!("{prefix}-user-actions");
            assert_eq!(ubar.element_id(), &name(&want));
            let s = ubar.style();
            assert_eq!(s.visibility, Some(Visibility::Hidden));
            let _ = ubar.into_any_element();
        }

        // Individual buttons stay visible (also reused inline for branched replies).
        let mut inline = build_assistant_action_button(
            "inline-branch".into(),
            Icon::GitBranch,
            "Branch",
            TranscriptAction::BranchFrom("a1".into()),
            &theme,
            &handler,
        );
        assert_eq!(inline.style().visibility, None);
    }
}

#[test]
fn hover_bars_mount_reply_action_button_when_target_is_quotable() {
    assert_eq!(reply_action_for(ReplyToAuthor::User, "", "hello"), None);
    assert_eq!(reply_action_for(ReplyToAuthor::User, "u1", " \n\t "), None);
    assert_eq!(
        reply_action_for(ReplyToAuthor::Assistant, "a1", "  line\tone  "),
        Some(TranscriptAction::ReplyTo(ReplyTo {
            author: ReplyToAuthor::Assistant,
            excerpt: "line one".into(),
            message_id: Some("a1".into()),
            row_id: None,
        }))
    );
    let theme = Theme::dark();
    let msg = TranscriptMessage {
        id: "a1".into(),
        role: MessageRole::Assistant,
        content: "Answer text".into(),
        ..TranscriptMessage::default()
    };
    let ha: ActionHandler = Rc::new(|_, _, _| {});
    // Reply + Branch + Copy + Regenerate -> 4 handler clones (5 total).
    let abar = render_assistant_hover_actions("p", &msg, "p-g".into(), &theme, &ha);
    assert_eq!(Rc::strong_count(&ha), 5);
    drop(abar);

    let hu: ActionHandler = Rc::new(|_, _, _| {});
    // Reply + Edit + Copy -> 3 handler clones (4 total) when target_id is non-empty.
    let ubar = render_user_hover_actions_for_message("sticky-u1", "u1", "Hi", &theme, &hu);
    assert_eq!(Rc::strong_count(&hu), 4);
    drop(ubar);

    let hu_blank: ActionHandler = Rc::new(|_, _, _| {});
    // Copy only when target_id is empty.
    let ubar_blank = render_user_hover_actions_for_message("p", "", "Hi", &theme, &hu_blank);
    assert_eq!(Rc::strong_count(&hu_blank), 2);
    drop(ubar_blank);
}
