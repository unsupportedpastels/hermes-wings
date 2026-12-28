//! Focused unit tests for `provider_wait` rendering and `RB-7` / `RB-10` message IDs.

use super::*;
use crate::model::{ApprovalCardModel, ClarifyCardModel, ToolCallItem, ToolCallStatus};
use gpui::{IntoElement, px, size};

#[test]
fn message_prefix_disambiguates_empty_and_duplicate_ids() {
    let theme = Theme::dark();
    let state = TranscriptState::default();
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let mut sticky = Vec::new();
    for (idx, id) in [
        (0, ""),
        (1, "0"),
        (2, "dup"),
        (3, "dup"),
        (4, "5-a"),
        (5, "a"),
    ] {
        let msg = TranscriptMessage {
            id: id.into(),
            role: MessageRole::User,
            content: "hello".into(),
            ..Default::default()
        };
        let _ = render_message_tracked(idx, &msg, &state, &theme, &handler, None, &mut sticky);
    }
    let got: Vec<&str> = sticky.iter().map(|e| e.sticky_prefix.as_str()).collect();
    assert_eq!(
        got,
        vec![
            "sticky-msg-0--0",
            "sticky-msg-1-0-1",
            "sticky-msg-2-dup-2",
            "sticky-msg-3-dup-3",
            "sticky-msg-4-5-a-4",
            "sticky-msg-5-a-5",
        ]
    );
    let asst = TranscriptMessage {
        id: "m1".into(),
        role: MessageRole::Assistant,
        content: "Settled".into(),
        ..Default::default()
    };
    let (a0, s0) = render_message_tracked(0, &asst, &state, &theme, &handler, None, &mut sticky);
    let (a1, s1) = render_message_tracked(1, &asst, &state, &theme, &handler, None, &mut sticky);
    assert!(s0.is_none() && s1.is_none() && sticky.len() == 6);
    let _ = (a0.into_any_element(), a1.into_any_element());
}

#[test]
fn provider_wait_and_empty_reasoning_render_without_changing_resting_predicates() {
    let user = TranscriptMessage {
        id: "u1".into(),
        role: MessageRole::User,
        content: "hi".into(),
        ..Default::default()
    };
    let make = |id: &str, streaming: bool, content: &str, reason: Option<&str>| TranscriptMessage {
        id: id.into(),
        role: MessageRole::Assistant,
        streaming,
        content: content.into(),
        reasoning_summary: reason.map(str::to_owned),
        ..Default::default()
    };
    let mut with_approval = make("a1", true, "Partial", None);
    with_approval.approval = Some(ApprovalCardModel::default());
    let mut with_clarify = make("a1", true, "Partial", None);
    with_clarify.clarify = Some(ClarifyCardModel::default());
    let mut with_tool = make("a1", true, "Partial", None);
    with_tool.tool_calls = vec![ToolCallItem {
        id: "t1".into(),
        status: ToolCallStatus::Running,
        ..Default::default()
    }];
    assert!(!message_shows_inline_wait_row(&with_approval, false));
    assert!(!message_shows_inline_wait_row(&with_clarify, false));
    assert!(!message_shows_inline_wait_row(&with_tool, false));
    assert!(!message_shows_inline_wait_row(
        &make("a1", true, "", Some("Thinking")),
        true
    ));
    let mut toggle_state = TranscriptState {
        messages: vec![make("m1", false, "", Some("Step"))].into(),
        ..Default::default()
    };
    assert!(toggle_state.apply_action(&TranscriptAction::ToggleReasoning("m1".into())));
    assert!(toggle_state.messages[0].reasoning_expanded);
    let cases = [
        (true, vec![user.clone(), make("a1", true, "Partial", None)]),
        (
            true,
            vec![user.clone(), make("a1", true, "", Some("Thinking"))],
        ),
        (
            true,
            vec![user.clone(), make("a1", false, "", Some("Thinking"))],
        ),
        (
            false,
            vec![user.clone(), make("a1", false, "", Some("Thought"))],
        ),
        (true, vec![user.clone(), with_approval]),
        (true, vec![user.clone(), with_clarify]),
        (true, vec![user.clone(), with_tool]),
        (
            true,
            vec![
                make("", false, "", Some("R0")),
                make("", true, "", Some("R1")),
            ],
        ),
    ];
    let vp = Viewport {
        size: size(px(800.0), px(400.0)),
        anchor: None,
    };
    for theme in [Theme::dark(), Theme::light()] {
        for wait in [None, Some("   "), Some("⚠ no output — reconnecting")] {
            for (busy, msgs) in &cases {
                let st = TranscriptState {
                    busy: *busy,
                    provider_wait: wait.map(str::to_owned),
                    messages: msgs.clone().into(),
                    ..Default::default()
                };
                if wait.is_none() {
                    assert!(!should_show_tail_wait_row(&st));
                }
                let _ = render_transcript(&st, &theme, |_, _, _| {}).into_any_element();
                let mut metrics = Metrics::default();
                let _ = render_transcript_windowed(
                    &st,
                    Some(vp),
                    Some(&mut metrics),
                    &theme,
                    |_, _, _| {},
                )
                .into_any_element();
            }
        }
    }
}

#[test]
fn tool_row_uses_scaffold_tokens_and_resting_opacity() {
    use gpui::Styled;
    use wings_tokens::generated::colors::{CONVERSATION_SCAFFOLD_META, CONVERSATION_SCAFFOLD_TEXT};
    use wings_ui::ThemeSkin;

    use crate::cards::{SCAFFOLD_REST_OPACITY, render_tool_card, tool_title_color};

    for skin in [ThemeSkin::Portal, ThemeSkin::Noir, ThemeSkin::Mono] {
        for base in [Theme::dark(), Theme::light()] {
            let t = base.with_skin(skin);
            let c = |k, v| t.token_color(k, v);
            let text = c("conversation-scaffold-text", CONVERSATION_SCAFFOLD_TEXT);
            let meta = c("conversation-scaffold-meta", CONVERSATION_SCAFFOLD_META);
            let tc = |status| {
                let item = ToolCallItem {
                    status,
                    ..Default::default()
                };
                tool_title_color(&item, &t)
            };
            assert_eq!(tc(ToolCallStatus::Done), text);
            assert_eq!(tc(ToolCallStatus::Running), meta);
            let failed = wings_tokens::generated::colors::COLOR_DESTRUCTIVE;
            assert_eq!(tc(ToolCallStatus::Error), c("color-destructive", failed));
            for expanded in [false, true] {
                let item = ToolCallItem {
                    id: format!("clarify-{expanded}"),
                    name: "clarify".into(),
                    title: "Asked a question".into(),
                    status: ToolCallStatus::Done,
                    expanded,
                    ..Default::default()
                };
                let mut card = render_tool_card(&item, &t, |_, _, _| {});
                assert_eq!(card.style().opacity, Some(SCAFFOLD_REST_OPACITY));
                let _ = card.into_any_element();
                // Only an open diff is read at full strength.
                let edit = ToolCallItem {
                    name: "patch".into(),
                    inline_diff: Some("+a".into()),
                    ..item
                };
                let mut card = render_tool_card(&edit, &t, |_, _, _| {});
                let want = (!expanded).then_some(SCAFFOLD_REST_OPACITY);
                assert_eq!(card.style().opacity, want);
            }
        }
    }
    assert_eq!(SCAFFOLD_REST_OPACITY, 0.67);
}

/// Links use the theme's own primary color, whatever the accent (`--ref-color: var(--dt-primary)`).
#[test]
fn chat_links_follow_the_theme() {
    let theme = Theme::light().with_builtin("github").expect("built-in");
    let theme = theme.with_accent(wings_ui::PortalAccent::Cyan);
    let mut pr = crate::link_cards::render_pr_chip(
        "p",
        1,
        "https://github.com/a/b/pull/1",
        None,
        None,
        &theme,
        |_, _, _| {},
    );
    let ink = pr.style().text.color.expect("ink");
    assert_eq!(ink, theme.primary());
    assert_ne!(ink, theme.text_brand());
}
