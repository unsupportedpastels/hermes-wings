//! Unit and GPUI tests for `/` and `@` completion detection, filtering, acceptance,
//! deferred popover rendering, keyboard interception, and bounded [`PromptHistory`] recall.

use std::rc::Rc;

use gpui::{Display, Keystroke, Modifiers, Overflow, Refineable, Style, Styled};
use wings_ui::Theme;

use super::*;
use crate::input_keys::{KeyCommand, is_completion_owned_command};
use crate::model::prompt_history::{MAX_PROMPT_HISTORY, PromptHistory};
use crate::model::{ComposerAction, ComposerState, record_click_actions};

fn item(
    trigger: char,
    insert: &str,
    label: &str,
    desc: Option<&str>,
    kind: CompletionKind,
) -> CompletionItem {
    CompletionItem {
        trigger,
        insert: insert.to_owned(),
        label: label.to_owned(),
        description: desc.map(str::to_owned),
        kind,
    }
}

fn sample_slash_catalog() -> Vec<CompletionItem> {
    vec![
        item(
            '/',
            "/help",
            "/help",
            Some("Show commands"),
            CompletionKind::Command,
        ),
        item(
            '/',
            "/model",
            "/model",
            Some("Switch model"),
            CompletionKind::Command,
        ),
        item(
            '/',
            "/memory",
            "/memory",
            Some("Inspect memory"),
            CompletionKind::Command,
        ),
        item(
            '/',
            "/deploy",
            "/deploy",
            Some("Run deploy skill"),
            CompletionKind::Skill,
        ),
        item(
            '/',
            "/remove",
            "/remove",
            Some("Remove item"),
            CompletionKind::Command,
        ),
    ]
}

fn sample_at_catalog() -> Vec<CompletionItem> {
    vec![
        item(
            '@',
            "@file:",
            "@file:",
            Some("Attach a file reference"),
            CompletionKind::Ref,
        ),
        item(
            '@',
            "@folder:",
            "@folder:",
            Some("Attach a folder reference"),
            CompletionKind::Ref,
        ),
        item(
            '@',
            "@diff",
            "@diff",
            Some("Working tree git diff"),
            CompletionKind::Ref,
        ),
        item(
            '@',
            "@staged",
            "@staged",
            Some("Staged git diff"),
            CompletionKind::Ref,
        ),
        item(
            '@',
            "@hermes",
            "@hermes",
            Some("Default agent"),
            CompletionKind::Agent,
        ),
    ]
}

fn stroke(key: &str, modifiers: Modifiers) -> Keystroke {
    Keystroke {
        modifiers,
        key: key.to_owned(),
        key_char: None,
    }
}

#[test]
fn detect_trigger_accepts_boundaries_and_ignores_midword_emails_urls_and_paths() {
    assert_eq!(
        detect_trigger("/", 1),
        Some(ActiveTrigger {
            trigger: '/',
            range: 0..1,
            query: ""
        })
    );
    assert_eq!(
        detect_trigger("/mod", 4),
        Some(ActiveTrigger {
            trigger: '/',
            range: 0..4,
            query: "mod"
        })
    );
    assert_eq!(
        detect_trigger("hello /mo", 9),
        Some(ActiveTrigger {
            trigger: '/',
            range: 6..9,
            query: "mo"
        })
    );
    assert_eq!(
        detect_trigger("line1\n/mo", 9),
        Some(ActiveTrigger {
            trigger: '/',
            range: 6..9,
            query: "mo"
        })
    );
    assert_eq!(
        detect_trigger("see @di", 7),
        Some(ActiveTrigger {
            trigger: '@',
            range: 4..7,
            query: "di"
        })
    );
    assert_eq!(
        detect_trigger("café @file:src/a", "café @file:src/a".len()),
        Some(ActiveTrigger {
            trigger: '@',
            range: "café ".len().."café @file:src/a".len(),
            query: "file:src/a",
        })
    );
    // Mid-word, emails, URLs, and multi-segment paths never trigger.
    for text in [
        "",
        "hello",
        "a@b.com",
        "foo@bar",
        "https://x/y",
        "http://example.com/a",
        "foo/bar",
        "/usr/local",
        "//double",
        "@diff ",
    ] {
        assert_eq!(detect_trigger(text, text.len()), None, "text={text:?}");
    }
    // Past a command's name the whole command is completed, so its options can be offered.
    let options = detect_trigger("/model gp", 9).unwrap();
    assert_eq!((options.range, options.query), (0..9, "model gp"));
    assert_eq!(detect_trigger("/goal see @src", 14).unwrap().query, "src");
    assert_eq!(detect_trigger("/goal a\nb", 9), None);
    // Mid-codepoint or out-of-bounds caret clamps cleanly without panicking.
    let utf8 = "é /m";
    assert_eq!(detect_trigger(utf8, 1), None);
    assert_eq!(
        detect_trigger(utf8, 999),
        Some(ActiveTrigger {
            trigger: '/',
            range: 3..5,
            query: "m"
        })
    );
}

#[test]
fn filter_ranks_prefix_first_and_an_empty_result_is_said() {
    let mut state = ComposerState {
        slash_catalog: sample_slash_catalog(),
        at_catalog: sample_at_catalog(),
        text: "/".into(),
        ..ComposerState::default()
    };
    assert!(state.refresh_completions(1));
    assert!(state.completion_open);
    assert_eq!(state.completion_items.len(), 5);
    state.completion_selected = 4;

    // Case-insensitive query ranks prefix `/model` before substrings `/memory`, `/remove`, and
    // other words start at the first line again.
    state.text = "/MO".into();
    assert!(state.refresh_completions(3));
    let inserts: Vec<&str> = state
        .completion_items
        .iter()
        .map(|i| i.insert.as_str())
        .collect();
    assert_eq!(inserts, vec!["/model", "/memory", "/remove"]);
    assert_eq!(state.completion_selected, 0);
    state.completion_selected = 2;

    // MoveCompletion wraps cleanly, including extreme negative deltas.
    assert!(state.apply_action(ComposerAction::MoveCompletion(1)));
    assert_eq!(state.completion_selected, 0);
    assert!(state.apply_action(ComposerAction::MoveCompletion(-1)));
    assert_eq!(state.completion_selected, 2);
    let _ = state.apply_action(ComposerAction::MoveCompletion(isize::MIN));
    assert!(state.completion_selected < state.completion_items.len());

    // Zero matches is said, except in a sentence or after a command's name.
    state.text = "/zzz".into();
    assert!(state.refresh_completions(4));
    assert!(state.completion_open);
    for text in ["see /zzz", "/zzz words"] {
        state.text = text.into();
        let _ = state.refresh_completions(text.len());
        assert!(!state.completion_open, "{text}");
    }
    assert!(state.completion_items.is_empty());
    assert_eq!(state.completion_selected, 0);

    // The typed command is picked, not the longer one listed first.
    let command = |name| item('/', name, name, None, CompletionKind::Command);
    state.slash_catalog = vec![command("/review-all"), command("/review")];
    state.text = "/review".into();
    assert!(state.refresh_completions(7));
    assert_eq!(state.completion_selected, 1);

    state.slash_catalog = (0..MAX_COMPLETION_ITEMS + 5)
        .map(|i| {
            let cmd = format!("/cmd-{i}");
            item('/', &cmd, &cmd, None, CompletionKind::Command)
        })
        .collect();
    state.text = "/cmd".into();
    assert!(state.refresh_completions(4));
    assert_eq!(state.completion_items.len(), MAX_COMPLETION_ITEMS);
}

#[test]
fn accepting_replaces_only_active_token_and_escape_closes() {
    let mut state = ComposerState {
        slash_catalog: sample_slash_catalog(),
        at_catalog: sample_at_catalog(),
        text: "please check @di right now".into(),
        ..ComposerState::default()
    };
    let caret = "please check @di".len();
    assert!(state.refresh_completions(caret));
    assert_eq!(state.completion_items[0].insert, "@diff");
    let next_caret = state.accept_completion_at(0, caret).expect("accepted");
    // Avoids duplicating the existing trailing space and leaves surrounding text untouched.
    assert_eq!(state.text, "please check @diff right now");
    assert_eq!(next_caret, "please check @diff ".len());
    assert!(!state.completion_open);

    // End-of-input command appends a trailing space.
    state.text = "/he".into();
    assert!(state.refresh_completions(3));
    assert!(state.apply_action(ComposerAction::AcceptCompletion(0)));
    assert_eq!(state.text, "/help ");
    assert!(!state.completion_open);

    // Prefix starter ending with `:` omits trailing space so the user can keep typing.
    state.text = "open @fi".into();
    assert!(state.refresh_completions(state.text.len()));
    assert!(state.apply_action(ComposerAction::AcceptCompletion(0)));
    assert_eq!(state.text, "open @file:");
    assert!(!state.completion_open);

    // Escape closes without altering text.
    state.text = "/m".into();
    assert!(state.refresh_completions(2));
    assert!(state.completion_open);
    let esc = Keystroke {
        modifiers: Modifiers::none(),
        key: "escape".into(),
        key_char: None,
    };
    assert_eq!(
        completion_key_action(&esc, true, 0, state.completion_items.len()),
        Some(ComposerAction::DismissCompletion)
    );
    assert!(state.apply_action(ComposerAction::DismissCompletion));
    assert!(!state.completion_open);
    assert_eq!(state.text, "/m");
}

#[test]
fn popover_scroll_is_block_layout_and_rows_bind_accept_actions() {
    let theme = Theme::dark();
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let mut state = ComposerState {
        slash_catalog: sample_slash_catalog(),
        text: "/m".into(),
        ..ComposerState::default()
    };
    assert!(render_completion_popover(&state, &theme, &handler).is_none());
    state.refresh_completions(2);
    assert!(render_completion_popover(&state, &theme, &handler).is_some());

    let (mut list, actions) =
        record_click_actions(|| build_completion_list(&state, &theme, &handler));
    let mut style = Style::default();
    style.refine(list.style());
    assert_eq!(style.display, Display::Block);
    assert_eq!(style.overflow.y, Overflow::Scroll);
    assert_eq!(
        actions,
        vec![
            ComposerAction::AcceptCompletion(0),
            ComposerAction::AcceptCompletion(1),
            ComposerAction::AcceptCompletion(2),
        ]
    );
}

#[test]
fn prompt_history_handles_prev_next_stash_dedup_and_cap_50() {
    let mut hist = PromptHistory::new();
    assert_eq!(hist.prev("draft"), None);
    assert_eq!(hist.next_entry(), None);

    hist.push("");
    hist.push("   \t\n  ");
    assert!(hist.is_empty());

    hist.push("first");
    hist.push("first");
    hist.push("second");
    hist.push("first");
    assert_eq!(hist.len(), 3);

    assert_eq!(hist.prev("wip"), Some("first"));
    assert_eq!(hist.prev("ignored"), Some("second"));
    assert_eq!(hist.prev("ignored"), Some("first"));
    assert_eq!(hist.prev("ignored"), None);
    assert_eq!(hist.next_entry(), Some("second"));
    assert_eq!(hist.next_entry(), Some("first"));
    assert_eq!(hist.next_entry(), Some("wip"));
    assert_eq!(hist.next_entry(), None);

    // Push resets active browsing state and evicts oldest past 50.
    let mut bounded = PromptHistory::new();
    for i in 0..65 {
        bounded.push(&format!("prompt-{i}"));
    }
    assert_eq!(bounded.len(), MAX_PROMPT_HISTORY);
    assert_eq!(
        bounded.entries().front().map(String::as_str),
        Some("prompt-15")
    );
    assert_eq!(
        bounded.entries().back().map(String::as_str),
        Some("prompt-64")
    );
}

#[test]
fn enter_tab_arrows_and_escape_resolve_only_when_open_and_unmodified() {
    let none = Modifiers::none();
    let shift = Modifiers {
        shift: true,
        ..none
    };
    assert_eq!(
        completion_key_action(&stroke("enter", none), false, 0, 3),
        None
    );
    assert_eq!(
        completion_key_action(&stroke("enter", shift), true, 0, 3),
        None
    );
    assert_eq!(
        completion_key_action(&stroke("enter", none), true, 1, 3),
        Some(ComposerAction::AcceptCompletion(1))
    );
    assert_eq!(
        completion_key_action(&stroke("tab", none), true, 99, 3),
        Some(ComposerAction::AcceptCompletion(2))
    );
    assert_eq!(
        completion_key_action(&stroke("up", none), true, 0, 3),
        Some(ComposerAction::MoveCompletion(-1))
    );
    assert_eq!(
        completion_key_action(&stroke("down", none), true, 0, 3),
        Some(ComposerAction::MoveCompletion(1))
    );
    assert_eq!(
        completion_key_action(&stroke("escape", none), true, 0, 0),
        Some(ComposerAction::DismissCompletion)
    );
    assert_eq!(
        completion_key_action(&stroke("enter", none), true, 0, 0),
        None
    );
    assert!(is_completion_owned_command(KeyCommand::Submit));
    assert!(is_completion_owned_command(KeyCommand::Tab));
    assert!(is_completion_owned_command(KeyCommand::Escape));
    assert!(is_completion_owned_command(KeyCommand::MoveUp {
        shift: false,
        doc: false
    }));
    assert!(is_completion_owned_command(KeyCommand::MoveDown {
        shift: false,
        doc: false
    }));
    assert!(!is_completion_owned_command(KeyCommand::MoveUp {
        shift: true,
        doc: false
    }));
    assert!(!is_completion_owned_command(KeyCommand::Newline));
}

// This leaf has no platform or webview dependency. Guard the protocol adapter it can reach.
fn install_test_guards() {
    wings_protocol::credentials::deny_os_keychain();
}

#[gpui::test]
fn undo_completion_recovers_mid_text_query_caret_and_previous_edit(cx: &mut gpui::TestAppContext) {
    use crate::{ComposerInput, ComposerInputEvent};
    use gpui::{Focusable, VisualTestContext};
    use std::cell::RefCell;

    install_test_guards();
    let win = cx.add_window(|window, cx| {
        Theme::dark().set_global(cx);
        let mut input = ComposerInput::new("", false, cx);
        input.set_text("📝  later", cx);
        input.set_cursor_offset("📝 ".len(), cx);
        window.activate_window();
        window.focus(&input.focus_handle(cx), cx);
        input
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.run_until_parked();
    vcx.simulate_input("@di");
    let events = Rc::new(RefCell::new(Vec::new()));
    win.update(&mut vcx, |input, window, cx| {
        let seen = Rc::clone(&events);
        window
            .subscribe(
                &cx.entity(),
                cx,
                move |_, event: &ComposerInputEvent, _, _| {
                    seen.borrow_mut().push(event.clone());
                },
            )
            .detach();
        let mut state = ComposerState {
            text: input.text().into(),
            at_catalog: sample_at_catalog(),
            ..ComposerState::default()
        };
        let caret = input.cursor_offset();
        assert!(state.refresh_completions(caret));
        let next = state.accept_completion_at(0, caret).unwrap();
        input.set_text_with_caret(state.text, next, cx);
    })
    .unwrap();
    let check = |vcx: &VisualTestContext, text: &str, prefix: &str| {
        win.read_with(vcx, |input, _| {
            assert_eq!(input.text(), text);
            assert_eq!(input.selected_range(), prefix.len()..prefix.len());
        })
        .unwrap();
    };
    check(&vcx, "📝 @diff later", "📝 @diff ");
    assert!(events.borrow().is_empty());
    vcx.simulate_keystrokes("secondary-z");
    check(&vcx, "📝 @di later", "📝 @di");
    assert_eq!(
        *events.borrow(),
        [ComposerInputEvent::Changed("📝 @di later".into())]
    );
    vcx.dispatch_action(crate::edit_menu::Redo);
    check(&vcx, "📝 @diff later", "📝 @diff ");
    vcx.dispatch_action(crate::edit_menu::Undo);
    vcx.simulate_keystrokes("secondary-z");
    check(&vcx, "📝  later", "📝 ");
}

#[test]
fn mid_text_accept_replaces_only_trigger_and_sets_caret() {
    let mut state = ComposerState {
        slash_catalog: sample_slash_catalog(),
        text: "hello /de world".into(),
        ..ComposerState::default()
    };
    let caret = "hello /de".len();
    assert!(state.refresh_completions(caret));
    assert_eq!(state.completion_cursor, caret);
    assert_eq!(state.completion_range, Some("hello ".len()..caret));

    assert!(state.apply_action(ComposerAction::AcceptCompletion(0)));
    assert_eq!(state.text, "hello /deploy world");
    let expected = "hello /deploy ".len();
    assert_eq!(state.pending_completion_caret, Some(expected));
    assert_eq!(state.completion_cursor, expected);
    assert!(!state.completion_open);
    assert_eq!(state.completion_range, None);

    // Dismissing after re-opening clears any stale pending caret and range.
    state.text = "hello /de world".into();
    assert!(state.refresh_completions(caret));
    assert_eq!(state.pending_completion_caret, None);
    assert!(state.apply_action(ComposerAction::DismissCompletion));
    assert_eq!(state.completion_range, None);
    assert_eq!(state.pending_completion_caret, None);
}

#[test]
fn refresh_completions_tracks_cursor_when_closed_and_is_noop_when_unchanged() {
    let mut state = ComposerState {
        text: "hello /de world".into(),
        ..ComposerState::default()
    };
    let caret = "hello /de".len();
    assert!(!state.refresh_completions(caret));
    assert!(!state.completion_open);
    assert_eq!(state.completion_cursor, caret);
    assert_eq!(state.completion_range, None);

    // Once catalog arrives, refreshing at the stored cursor opens the popover mid-text.
    state.slash_catalog = sample_slash_catalog();
    assert!(state.refresh_completions(state.completion_cursor));
    assert!(state.completion_open);
    assert_eq!(state.completion_items[0].insert, "/deploy");

    // Repeated refresh with unchanged text, cursor, and catalog is a no-op.
    assert!(!state.refresh_completions(caret));

    // Non-trigger text stays closed and returns false on repeated edits.
    state.text = "hello world".into();
    assert!(state.refresh_completions(state.text.len()));
    assert!(!state.completion_open);
    assert!(!state.refresh_completions(state.text.len()));
}

#[test]
fn a_lone_question_mark_shows_the_quick_help() {
    let theme = Theme::dark();
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let shown = |text: &str| {
        let state = ComposerState {
            text: text.into(),
            ..ComposerState::default()
        };
        render_completion_popover(&state, &theme, &handler).is_some()
    };
    assert!(shown("?"));
    assert!(!shown("? "));
    assert!(!shown(""));
}

#[test]
fn kind_icons_match_desktop_reference_kinds() {
    use wings_icons::generated::Icon;

    let cases = [
        (CompletionKind::Command, '/', "/help", Some(Icon::Terminal)),
        (CompletionKind::Skill, '/', "/skill", Some(Icon::Skills)),
        (CompletionKind::Agent, '@', "@agent", Some(Icon::Bot)),
        (
            CompletionKind::Session,
            '@',
            "@session:1",
            Some(Icon::Chats),
        ),
        (CompletionKind::Emoji, ':', ":smile:", None),
        (CompletionKind::File, '@', "@file:a.rs", Some(Icon::Files)),
        (
            CompletionKind::Folder,
            '@',
            "@folder:src",
            Some(Icon::Folder),
        ),
        (CompletionKind::Ref, '@', "@folder:src", Some(Icon::Folder)),
        (CompletionKind::Ref, '@', "@diff", Some(Icon::GitCommit)),
        (CompletionKind::Ref, '@', "@staged", Some(Icon::PlusBox)),
        (CompletionKind::Ref, '@', "@file:a.rs", Some(Icon::Files)),
    ];
    for (kind, trigger, insert, expected) in cases {
        let entry = item(trigger, insert, insert, None, kind);
        assert_eq!(kind_icon(&entry), expected, "for {kind:?} {insert}");
    }
}
