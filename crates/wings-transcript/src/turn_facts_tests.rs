use super::*;

fn msg(id: &str, role: MessageRole, text: &str) -> TranscriptMessage {
    TranscriptMessage {
        id: id.into(),
        role,
        content: text.into(),
        facts: TurnFacts {
            rewindable: role == MessageRole::User,
            ..TurnFacts::default()
        },
        ..TranscriptMessage::default()
    }
}

/// Prompt, two replies around a tool call, prompt, one reply.
fn chat() -> TranscriptState {
    let (user, reply) = (MessageRole::User, MessageRole::Assistant);
    TranscriptState {
        messages: vec![
            msg("u1", user, "Go"),
            msg("a1", reply, " First. "),
            msg("t1", reply, ""),
            msg("a2", reply, "Second."),
            msg("u2", user, "More"),
            msg("a3", reply, "Third."),
        ]
        .into(),
        prompt_ui: PromptUi {
            writable: true,
            can_read: true,
            seconds: [("u1".to_owned(), 72), ("u2".to_owned(), 0)].into(),
            ..PromptUi::default()
        },
        ..TranscriptState::default()
    }
}

fn facts<'a>(state: &'a TranscriptState, id: &str) -> &'a TurnFacts {
    &state.messages.iter().find(|m| m.id == id).unwrap().facts
}

#[test]
fn time_and_full_response_belong_to_the_whole_reply() {
    let mut state = chat();
    assert!(state.refresh_facts());
    assert!(
        !state.refresh_facts(),
        "nothing changed, so nothing repaints"
    );
    assert_eq!(facts(&state, "a1").seconds, None);
    assert_eq!(facts(&state, "a2").seconds, Some(72));
    assert_eq!(facts(&state, "a3").seconds, Some(1));
    assert!(facts(&state, "a2").in_group && !facts(&state, "a3").in_group);
    let full = full_response(&state.messages, "a2");
    assert_eq!(full.as_deref(), Some("First.\n\nSecond."));
    assert_eq!(full_response(&state.messages, "u1"), None);
    assert_eq!(
        (format_elapsed(59), format_elapsed(125)),
        ("59s".into(), "2:05".into())
    );
}

#[test]
fn a_running_turn_offers_stop_and_older_prompts_restore() {
    let mut state = chat();
    state.prompt_ui.busy = true;
    state.refresh_facts();
    assert_eq!(facts(&state, "u2").control, PromptControl::Stop);
    assert_eq!(facts(&state, "u1").control, PromptControl::Restore);
    assert_eq!(facts(&state, "a3").seconds, None);
    // Never offered where the gateway would refuse: read-only, offline, or compacted away.
    state.prompt_ui.writable = false;
    state.refresh_facts();
    assert_eq!(facts(&state, "u1").control, PromptControl::None);
    state.prompt_ui.writable = true;
    state.messages[0].facts.rewindable = false;
    state.refresh_facts();
    assert_eq!(facts(&state, "u1").control, PromptControl::None);
}

#[test]
fn stopped_and_continuing_show_on_the_last_message_only() {
    let mut state = chat();
    state.messages[3].facts.interrupted = true;
    state.messages[5].facts.interrupted = true;
    state.prompt_ui.continuing = true;
    state.refresh_facts();
    assert_eq!(facts(&state, "a2").end, ReplyEnd::Stopped);
    assert_eq!(facts(&state, "a3").end, ReplyEnd::Continuing);
    assert_eq!(facts(&state, "a1").end, ReplyEnd::Finished);
    state.prompt_ui.continuing = false;
    state.refresh_facts();
    assert_eq!(facts(&state, "a3").end, ReplyEnd::Stopped);
    let theme = Theme::dark();
    assert!(reply_end_mark(ReplyEnd::Finished, &theme).is_none());
    assert!(reply_end_mark(ReplyEnd::Stopped, &theme).is_some());
}

#[test]
fn one_voice_at_a_time() {
    let mut state = chat();
    state.prompt_ui.reading = Some(("a3".into(), ReadAloud::Speaking));
    state.refresh_facts();
    assert_eq!(facts(&state, "a3").read_aloud, ReadAloud::Speaking);
    assert_eq!(facts(&state, "a2").read_aloud, ReadAloud::Blocked);
    assert_eq!(facts(&state, "t1").read_aloud, ReadAloud::Off);
    state.prompt_ui.reading = None;
    state.prompt_ui.blocked = true;
    state.refresh_facts();
    assert_eq!(facts(&state, "a3").read_aloud, ReadAloud::Blocked);
}

#[test]
fn system_rows_reset_turn_duration_and_background_delivery_carries_its_own() {
    let mut delivery = msg("s1", MessageRole::System, "Subagent Task Completed");
    delivery.notice_kind = Some("async_delegation_complete".into());
    let plain = msg("s2", MessageRole::System, "Compacted");
    let mut state = TranscriptState {
        messages: vec![
            msg("u1", MessageRole::User, "Go"),
            msg("a1", MessageRole::Assistant, "First."),
            delivery,
            msg("a2", MessageRole::Assistant, "Second."),
            plain,
            msg("a3", MessageRole::Assistant, "Third."),
        ]
        .into(),
        prompt_ui: PromptUi {
            seconds: [("s1".to_owned(), 110)].into(),
            ..PromptUi::default()
        },
        ..TranscriptState::default()
    };
    state.refresh_facts();
    assert_eq!(facts(&state, "a1").seconds, None);
    assert_eq!(facts(&state, "a2").seconds, Some(110));
    assert_eq!(facts(&state, "a3").seconds, None);

    // An earlier prompt's time must not leak past a system row or background delivery either.
    state.prompt_ui.seconds.insert("u1".to_owned(), 15);
    state.prompt_ui.seconds.remove("s1");
    state.refresh_facts();
    assert_eq!(facts(&state, "a1").seconds, Some(15));
    assert_eq!(facts(&state, "a2").seconds, None);
    assert_eq!(facts(&state, "a3").seconds, None);
}

#[test]
fn background_delivery_disables_refresh_and_error_retry_until_next_user_prompt() {
    use crate::error_card_model::ErrorCardItem;
    use crate::message_actions::regenerate_action_for;
    use wings_protocol::core::error_surface::{ErrorAction, ErrorSurface};

    let mut delivery = msg("s1", MessageRole::System, "Background process matched");
    delivery.notice_kind = Some("process_complete".into());
    let mut state = TranscriptState {
        messages: vec![
            msg("u1", MessageRole::User, "First"),
            msg("a1", MessageRole::Assistant, "Reply 1"),
            delivery,
            msg("a2", MessageRole::Assistant, "Reply to notice"),
            msg("u2", MessageRole::User, "Second"),
            msg("a3", MessageRole::Assistant, "Reply 2"),
        ]
        .into(),
        ..TranscriptState::default()
    };
    state.refresh_facts();
    assert!(!facts(&state, "a1").answers_delivered);
    assert!(facts(&state, "a2").answers_delivered);
    assert!(!facts(&state, "a3").answers_delivered);
    assert!(regenerate_action_for(&state.messages[1]).is_some());
    assert!(regenerate_action_for(&state.messages[3]).is_none());
    assert!(regenerate_action_for(&state.messages[5]).is_some());

    let surface = ErrorSurface {
        code: "stream_drop".into(),
        layer: "streaming".into(),
        retryable: true,
        ..Default::default()
    };
    let mut card = ErrorCardItem {
        surface: Some(surface),
        answers_delivered: false,
        ..Default::default()
    };
    assert_eq!(card.actions(0).primary, Some(ErrorAction::Retry));
    card.answers_delivered = true;
    assert_eq!(card.actions(0).primary, None);
    assert_eq!(card.actions(0).secondary, None);
}
