use std::rc::Rc;

use gpui::{ElementId, FlexDirection, InteractiveElement, IntoElement, Length, Styled, div, px};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_protocol::core::{ReplyTo, ReplyToAuthor};
use wings_tokens::generated::{colors, font_size, radius};
use wings_ui::{Theme, ThemeSkin};

use super::edit_banner::{
    EDIT_BANNER_CANCEL_LABEL, EDIT_BANNER_LABEL, EDIT_ICON, EditSubmit, EditingMessage,
    edit_banner_text, find_edit_row, prepare_edit_submit, prepare_edit_submit_input,
    render_edit_banner, render_edit_banner_if_some, wrap_with_edit_banner,
};
use super::{COMPOSER_MAX_WIDTH_PX, COMPOSER_MIN_HEIGHT_PX, render_composer};
use crate::model::{
    ActionHandler, CompletionItem, CompletionKind, ComposerAction, ComposerState,
    record_click_actions,
};
use crate::reply_bar::{
    REPLY_BAR_GAP_PX, REPLY_BAR_LINE_HEIGHT_PX, REPLY_BAR_MARGIN_BOTTOM_PX, REPLY_BAR_MARGIN_X_PX,
    REPLY_BAR_PAD_X_PX, REPLY_BAR_PAD_Y_PX, REPLY_EXCERPT_LIMIT,
};

fn sample_edit(id: &str, preview: &str) -> EditingMessage {
    EditingMessage {
        id: id.to_owned(),
        original_preview: preview.to_owned(),
    }
}

fn sample_reply(id: &str, excerpt: &str) -> ReplyTo {
    ReplyTo {
        author: ReplyToAuthor::Assistant,
        excerpt: excerpt.to_owned(),
        message_id: Some(id.to_owned()),
        row_id: Some(11),
    }
}

#[test]
fn begin_edit_sets_editing_message_populates_text_and_clears_reply() {
    let mut state = ComposerState::default().with_pending_reply(Some(sample_reply("m-1", "quote")));
    assert_eq!(state.editing_message, None);
    state.slash_catalog = vec![CompletionItem {
        trigger: '/',
        insert: "/help".into(),
        label: "/help".into(),
        description: None,
        kind: CompletionKind::Command,
    }];
    state.text = "/he".into();
    assert!(state.refresh_completions(3));
    assert!(state.completion_open);

    state.begin_edit("row-7".into(), "  hello\n\tworld  ".into());
    assert_eq!(state.pending_reply, None);
    assert_eq!(state.text, "  hello\n\tworld  ");
    assert!(!state.completion_open);
    assert_eq!(
        state.editing_message,
        Some(sample_edit("row-7", "hello world"))
    );
}

#[test]
fn cancel_edit_clears_editing_message_and_text_and_is_noop_when_idle() {
    let mut state = ComposerState {
        text: "unrelated draft".into(),
        ..ComposerState::default()
    };
    assert!(!state.apply_action(ComposerAction::CancelEdit));
    assert_eq!(state.text, "unrelated draft");
    assert_eq!(state.editing_message, None);

    state.begin_edit("row-3".into(), "original".into());
    state.text = "updated text".into();
    assert!(state.apply_action(ComposerAction::CancelEdit));
    assert_eq!(state.editing_message, None);
    assert!(state.text.is_empty());
    assert!(!state.apply_action(ComposerAction::CancelEdit));

    // Also clears cleanly when the user already emptied the input while editing.
    state.begin_edit("row-4".into(), "original".into());
    state.text.clear();
    assert!(state.apply_action(ComposerAction::CancelEdit));
    assert_eq!(state.editing_message, None);
    assert!(state.text.is_empty());
}

#[test]
fn prepare_edit_submit_dispatches_edit_instead_of_send_and_blocks_invalid() {
    let mut state = ComposerState::default();
    assert_eq!(prepare_edit_submit(&state), EditSubmit::NotEditing);

    state.begin_edit("row-9".into(), "old prompt".into());
    state.text = "   new prompt  ".into();
    assert_eq!(
        prepare_edit_submit(&state),
        EditSubmit::Dispatch {
            id: "row-9".into(),
            text: "new prompt".into(),
        }
    );

    // Busy chats still allow edit dispatch because Client::edit_message interrupts first.
    state.busy = true;
    assert_eq!(
        prepare_edit_submit(&state),
        EditSubmit::Dispatch {
            id: "row-9".into(),
            text: "new prompt".into(),
        }
    );

    // Blank draft or send_disabled blocks edit submission instead of falling through to send.
    state.busy = false;
    state.text = "  \n\t ".into();
    assert_eq!(prepare_edit_submit(&state), EditSubmit::Blocked);

    // Empty state.text falls back to live input text, matching workspace submit hooks.
    state.text.clear();
    assert_eq!(
        prepare_edit_submit_input(&state, "  from input "),
        EditSubmit::Dispatch {
            id: "row-9".into(),
            text: "from input".into(),
        }
    );

    state.text = "new prompt".into();
    state.send_disabled = true;
    assert_eq!(prepare_edit_submit(&state), EditSubmit::Blocked);
}

#[test]
fn find_edit_row_resolves_row_key_and_durable_id_for_user_rows_only() {
    let rows = [
        (10, Some(100), true),
        (11, Some(101), false),
        (12, Some(102), true),
        (13, None, true),
        (14, Some(0), true),
    ];
    assert_eq!(find_edit_row(rows, "row-10"), Some(0));
    assert_eq!(find_edit_row(rows, "row-12"), Some(2));
    assert_eq!(find_edit_row(rows, "row-13"), Some(3));
    assert_eq!(find_edit_row(rows, "row-11"), None);
    assert_eq!(find_edit_row(rows, "102"), Some(2));
    assert_eq!(
        find_edit_row(rows, "history-synthetic-reply-row-102"),
        Some(2)
    );
    assert_eq!(find_edit_row(rows, "101"), None);
    assert_eq!(find_edit_row(rows, "0"), None);
    assert_eq!(find_edit_row(rows, "history-synthetic-reply-row-0"), None);
    assert_eq!(find_edit_row(rows, "missing"), None);
    assert_eq!(find_edit_row(rows, "row-999"), None);
    assert_eq!(find_edit_row(rows, "999"), None);
}

#[test]
fn edit_banner_renders_empty_long_and_utf8_previews_without_panic() {
    assert_eq!(EDIT_ICON, Icon::Pencil);
    assert_eq!(EDIT_BANNER_LABEL, strings::ASSISTANT_THREAD_EDIT_MESSAGE);
    assert_eq!(EDIT_BANNER_CANCEL_LABEL, strings::COMMON_CANCEL);

    let (empty_prefix, empty_excerpt) = edit_banner_text(&sample_edit("r1", ""));
    assert_eq!(empty_prefix, strings::ASSISTANT_THREAD_EDIT_MESSAGE);
    assert_eq!(empty_excerpt, "");

    let (ws_prefix, ws_excerpt) = edit_banner_text(&sample_edit("r2", "  \t\r\n\u{00a0} "));
    assert_eq!(ws_prefix, strings::ASSISTANT_THREAD_EDIT_MESSAGE);
    assert_eq!(ws_excerpt, "");

    let theme = Theme::dark();
    let long_ascii = "a".repeat(REPLY_EXCERPT_LIMIT + 50);
    let long_utf8 = format!("{}é中😀🚀!", "x".repeat(REPLY_EXCERPT_LIMIT - 2));
    for preview in ["", "   \n ", "short line", &long_ascii, &long_utf8] {
        let edit = sample_edit("row-1", preview);
        let (prefix, excerpt) = edit_banner_text(&edit);
        if preview.trim().is_empty() {
            assert_eq!(prefix, EDIT_BANNER_LABEL);
            assert!(excerpt.is_empty());
        } else {
            assert_eq!(prefix, format!("{EDIT_BANNER_LABEL}: "));
            assert!(excerpt.chars().count() <= REPLY_EXCERPT_LIMIT);
        }
        let el = render_edit_banner(&edit, &theme, "edit-banner-sample", |_, _, _| {});
        let _ = el.into_any_element();
    }

    let (_, truncated) = edit_banner_text(&sample_edit("row-1", &long_utf8));
    assert_eq!(truncated.chars().count(), REPLY_EXCERPT_LIMIT);
    assert!(truncated.ends_with('…'));
    assert_eq!(
        truncated,
        format!("{}é…", "x".repeat(REPLY_EXCERPT_LIMIT - 2))
    );
}

#[test]
fn none_hides_edit_banner_and_drops_unused_callback() {
    let theme = Theme::dark();
    let tok = Rc::new(());
    let tok_ref = Rc::clone(&tok);
    let bar = render_edit_banner_if_some(None, &theme, "composer-edit-banner", move |_, _, _| {
        let _ = &tok_ref;
    });
    assert!(bar.is_none());
    assert_eq!(Rc::strong_count(&tok), 1);

    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let (mut passthrough, actions) =
        record_click_actions(|| wrap_with_edit_banner(div().w(px(123.0)), None, &theme, &handler));
    assert!(actions.is_empty());
    assert_eq!(
        passthrough.style().size.width,
        Some(Length::Definite(px(123.0).into()))
    );
}

#[test]
fn edit_banner_matches_reply_bar_tokens_across_themes_and_skins() {
    let target = sample_edit("row-5", "Earlier prompt");
    for skin in ThemeSkin::ALL {
        for base in [Theme::dark(), Theme::light()] {
            let theme = base.with_skin(skin);
            let tok = Rc::new(());
            let tok_ref = Rc::clone(&tok);
            let mut bar = render_edit_banner(&target, &theme, "edit-banner-1", move |_, _, _| {
                let _ = &tok_ref;
            });
            assert_eq!(Rc::strong_count(&tok), 2);
            assert_eq!(
                bar.interactivity().element_id,
                Some(ElementId::Name("edit-banner-1".into()))
            );
            let s = bar.style();
            assert_eq!(s.margin.left, Some(px(REPLY_BAR_MARGIN_X_PX).into()));
            assert_eq!(s.margin.right, Some(px(REPLY_BAR_MARGIN_X_PX).into()));
            assert_eq!(s.margin.bottom, Some(px(REPLY_BAR_MARGIN_BOTTOM_PX).into()));
            assert_eq!(s.gap.width, Some(px(REPLY_BAR_GAP_PX).into()));
            assert_eq!(s.padding.left, Some(px(REPLY_BAR_PAD_X_PX).into()));
            assert_eq!(s.padding.top, Some(px(REPLY_BAR_PAD_Y_PX).into()));
            assert_eq!(s.corner_radii.top_left, Some(px(radius::RADIUS_LG).into()));
            assert_eq!(s.border_widths.top, Some(px(1.0).into()));
            assert_eq!(
                s.border_color,
                Some(theme.token_color("ui-stroke-tertiary", colors::UI_STROKE_TERTIARY))
            );
            assert_eq!(
                s.background,
                Some(
                    theme
                        .token_color("ui-bg-elevated", colors::UI_BG_ELEVATED)
                        .into()
                )
            );
            assert_eq!(
                s.text.font_size,
                Some(px(font_size::CONVERSATION_CAPTION_FONT_SIZE).into())
            );
            assert_eq!(
                s.text.line_height,
                Some(px(REPLY_BAR_LINE_HEIGHT_PX).into())
            );
            assert_eq!(
                s.text.color,
                Some(theme.token_color("ui-text-secondary", colors::UI_TEXT_SECONDARY))
            );
            drop(bar);
        }
    }
}

#[test]
fn render_composer_wires_cancel_edit_and_keeps_reply_bar_exclusive() {
    let theme = Theme::dark();
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let edit = sample_edit("row-8", "Original message");

    let (mut wrapped, actions) =
        record_click_actions(|| wrap_with_edit_banner(div(), Some(&edit), &theme, &handler));
    assert_eq!(wrapped.style().flex_direction, Some(FlexDirection::Column));
    assert_eq!(
        wrapped.style().max_size.width,
        Some(Length::Definite(px(COMPOSER_MAX_WIDTH_PX).into()))
    );
    assert_eq!(actions, vec![ComposerAction::CancelEdit]);

    let (mut plain, plain_actions) =
        record_click_actions(|| render_composer(&ComposerState::default(), &theme, |_, _, _| {}));
    assert_eq!(
        plain.style().min_size.height,
        Some(px(COMPOSER_MIN_HEIGHT_PX).into())
    );
    assert!(!plain_actions.contains(&ComposerAction::CancelEdit));

    let with_edit_and_reply = ComposerState::default()
        .with_pending_reply(Some(sample_reply("m-1", "Quoted")))
        .with_editing_message(Some(edit));
    let (el, edit_actions) =
        record_click_actions(|| render_composer(&with_edit_and_reply, &theme, |_, _, _| {}));
    assert!(edit_actions.contains(&ComposerAction::CancelEdit));
    assert!(!edit_actions.contains(&ComposerAction::CancelReply));
    assert!(
        !edit_actions
            .iter()
            .any(|a| matches!(a, ComposerAction::JumpToReply(_)))
    );
    let _ = el.into_any_element();

    let with_tray = ComposerState {
        show_status_grip: true,
        background_task_count: 1,
        status_drawer_open: true,
        ..with_edit_and_reply
    };
    let (tray_el, tray_actions) =
        record_click_actions(|| render_composer(&with_tray, &theme, |_, _, _| {}));
    assert!(tray_actions.contains(&ComposerAction::CancelEdit));
    assert!(tray_actions.contains(&ComposerAction::ToggleStatusDrawer));
    let _ = tray_el.into_any_element();
}
