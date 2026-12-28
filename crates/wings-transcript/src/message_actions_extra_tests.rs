use std::rc::Rc;

use gpui::{FontFeatures, IntoElement, Styled};
use wings_ui::Theme;

use super::{
    build_hover_timestamp, edit_action_for, regenerate_action_for, render_assistant_hover_actions,
    render_user_hover_actions_for_message,
};
use crate::model::{
    ActionHandler, ErrorCardItem, MessageRole, TranscriptAction, TranscriptMessage, TranscriptState,
};
use crate::turn_facts::ReplyEnd;
use crate::view::{assistant_shows_hover_actions, render_transcript};
use crate::windowing::compute_fingerprints;

fn settled_assistant(id: &str) -> TranscriptMessage {
    TranscriptMessage {
        id: id.into(),
        role: MessageRole::Assistant,
        content: "Settled answer.".into(),
        ..TranscriptMessage::default()
    }
}

#[test]
fn regenerate_action_renders_only_for_settled_assistant_messages() {
    let settled = settled_assistant("a1");
    assert_eq!(
        regenerate_action_for(&settled),
        Some(TranscriptAction::RegenerateMessage("a1".into()))
    );
    assert!(assistant_shows_hover_actions(&settled));

    let mut streaming = settled.clone();
    streaming.streaming = true;
    assert_eq!(regenerate_action_for(&streaming), None);
    assert!(!assistant_shows_hover_actions(&streaming));

    for role in [MessageRole::User, MessageRole::System] {
        let mut msg = settled.clone();
        msg.role = role;
        assert_eq!(regenerate_action_for(&msg), None);
    }
    for bad_id in ["", "   "] {
        let mut msg = settled.clone();
        msg.id = bad_id.into();
        assert_eq!(regenerate_action_for(&msg), None);
    }
    for bad_content in ["", " \n\t "] {
        let mut msg = settled.clone();
        msg.content = bad_content.into();
        assert_eq!(regenerate_action_for(&msg), None);
    }
    let mut errored = settled.clone();
    errored.error_card = Some(ErrorCardItem::default());
    assert_eq!(regenerate_action_for(&errored), None);

    let theme = Theme::dark();
    let h_settled: ActionHandler = Rc::new(|_, _, _| {});
    let bar_settled =
        render_assistant_hover_actions("p", &settled, "p-g".into(), &theme, &h_settled);
    // Reply + Branch + Copy + Regenerate = 4 clones (+1 local = 5).
    assert_eq!(Rc::strong_count(&h_settled), 5);
    let _ = bar_settled.into_any_element();

    let h_stream: ActionHandler = Rc::new(|_, _, _| {});
    let bar_stream =
        render_assistant_hover_actions("p", &streaming, "p-g".into(), &theme, &h_stream);
    // Reply + Branch + Copy only (no Regenerate while streaming) = 3 clones (+1 local = 4).
    assert_eq!(Rc::strong_count(&h_stream), 4);
    let _ = bar_stream.into_any_element();
}

#[test]
fn user_edit_action_renders_only_for_identifiable_non_empty_messages() {
    assert_eq!(
        edit_action_for("u1", "Hello"),
        Some(TranscriptAction::EditMessage("u1".into()))
    );
    assert_eq!(edit_action_for("", "Hello"), None);
    assert_eq!(edit_action_for("   ", "Hello"), None);
    assert_eq!(edit_action_for("u1", ""), None);
    assert_eq!(edit_action_for("u1", " \t\n "), None);

    let theme = Theme::light();
    let h_full: ActionHandler = Rc::new(|_, _, _| {});
    let bar_full = render_user_hover_actions_for_message("u", "u1", "Hello", &theme, &h_full);
    // Reply + Edit + Copy = 3 clones (+1 local = 4).
    assert_eq!(Rc::strong_count(&h_full), 4);
    let _ = bar_full.into_any_element();

    let h_blank_id: ActionHandler = Rc::new(|_, _, _| {});
    let bar_blank = render_user_hover_actions_for_message("u", "", "Hello", &theme, &h_blank_id);
    // Copy only = 1 clone (+1 local = 2).
    assert_eq!(Rc::strong_count(&h_blank_id), 2);
    let _ = bar_blank.into_any_element();
}

#[test]
fn fingerprints_change_with_the_stopped_mark_and_timestamp() {
    let fps = |st: &TranscriptState| compute_fingerprints(st, &[], &[0.0, 0.0], 0);
    let base = TranscriptState {
        messages: vec![
            TranscriptMessage {
                timestamp: Some("3:27 PM".into()),
                ..settled_assistant("a1")
            },
            settled_assistant("a2"),
        ]
        .into(),
        ..TranscriptState::default()
    };
    let base_fp = fps(&base);

    type MsgMut = fn(&mut TranscriptMessage);
    let mutations: [(&str, MsgMut); 2] = [
        ("stopped", |m| m.facts.end = ReplyEnd::Stopped),
        ("editing", |m| m.facts.editing = true),
    ];
    for (label, mutate) in mutations {
        let mut next = base.clone();
        mutate(&mut next.messages[0]);
        let next_fp = fps(&next);
        assert_ne!(next_fp[0], base_fp[0], "{label} must change row 0 fp");
        assert_eq!(next_fp[1], base_fp[1], "{label} must not affect row 1 fp");
    }

    let mut cleared_ts = base.clone();
    cleared_ts.messages[0].timestamp = None;
    assert_ne!(fps(&cleared_ts)[0], base_fp[0]);
    // Other words on the same line take no more room.
    let mut later = base.clone();
    later.messages[0].timestamp = Some("yesterday".into());
    assert_eq!(fps(&later)[0], base_fp[0]);
}

#[test]
fn hover_timestamp_renders_muted_only_when_non_empty() {
    for theme in [Theme::dark(), Theme::light()] {
        for empty in [None, Some(""), Some("   \t ")] {
            assert!(build_hover_timestamp(empty, &theme).is_none());
        }
        let mut ts = build_hover_timestamp(Some(" 3:27 PM "), &theme).expect("timestamp");
        assert_eq!(
            ts.style().text.font_size,
            Some(
                wings_ui::scale::px(wings_tokens::generated::font_size::PORTAL_TYPE_META_SIZE)
                    .into()
            )
        );
        assert_eq!(
            ts.style().text.line_height,
            Some(wings_ui::scale::px(16.8).into())
        );
        assert_eq!(ts.style().text.color, Some(theme.text_tertiary()));
        assert_eq!(
            ts.style()
                .text
                .font_features
                .as_ref()
                .map(FontFeatures::tag_value_list),
            Some(&[("tnum".to_owned(), 1)][..])
        );
        let _ = ts.into_any_element();

        let mut msg = settled_assistant("a1");
        msg.timestamp = Some("3:27 PM".into());
        let h: ActionHandler = Rc::new(|_, _, _| {});
        let bar = render_assistant_hover_actions("p", &msg, "p-g".into(), &theme, &h);
        // Timestamp adds zero handler clones (still Reply + Branch + Copy + Regenerate = 4 + 1).
        assert_eq!(Rc::strong_count(&h), 5);
        let _ = bar.into_any_element();

        let state = TranscriptState {
            messages: vec![msg].into(),
            ..TranscriptState::default()
        };
        let _ = render_transcript(&state, &theme, |_, _, _| {}).into_any_element();
    }
}

#[test]
fn apply_action_returns_false_for_host_owned_message_actions() {
    let mut state = TranscriptState {
        messages: vec![settled_assistant("a1")].into(),
        ..TranscriptState::default()
    };
    for action in [
        TranscriptAction::RegenerateMessage("a1".into()),
        TranscriptAction::EditMessage("u1".into()),
        TranscriptAction::RestorePrompt("u1".into()),
    ] {
        assert!(!state.apply_action(&action));
    }
}

#[test]
fn transcript_hover_groups_stay_static_across_many_ids() {
    use std::collections::HashSet;

    let mut user_groups = HashSet::new();
    let mut sticky_groups = HashSet::new();
    for i in 0..40 {
        let id = format!("msg-{i}");
        user_groups.insert(super::user_message_group_name(&id));
        sticky_groups.insert(super::user_message_group_name(&format!("sticky-{id}-0")));
    }
    assert_eq!(user_groups.len(), 1, "user message group must stay static");
    assert_eq!(
        sticky_groups.len(),
        1,
        "sticky user message group must stay static"
    );
    assert_ne!(
        user_groups, sticky_groups,
        "sticky and inline user groups stay distinct"
    );
}
