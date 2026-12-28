//! Keyboard reach of the hover-only controls in the real workspace.

use gpui::{KeyDownEvent, KeyUpEvent, Keystroke, TestAppContext, VisualTestContext, WindowHandle};
use serde_json::Value;
use wings_i18n::generated::strings;

use crate::globals::register_globals;
use crate::workspace::WingsWorkspace;
use crate::{RuntimeOptions, install_test_guards};

/// More than every button on screen; each chat row and its menu is one.
const MAX_STOPS: usize = 120;

fn open(cx: &mut TestAppContext, preset: &str) -> WindowHandle<WingsWorkspace> {
    install_test_guards();
    let fixture = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/golden-state.json"
    );
    let opts = RuntimeOptions {
        fixture_mode: true,
        fixture_path: Some(fixture.into()),
        state_preset: Some(preset.to_owned()),
        single_instance_enabled: false,
        ..RuntimeOptions::default()
    };
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    cx.add_window(|window, cx| WingsWorkspace::new_for_options(opts, window, cx))
}

fn press(vcx: &mut VisualTestContext, key: &'static str) {
    let keystroke = Keystroke::parse(key).expect("keystroke");
    vcx.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    vcx.simulate_event(KeyUpEvent { keystroke });
    vcx.run_until_parked();
}

fn accessibility_tree(vcx: &mut VisualTestContext) -> Value {
    let json = vcx.update(|window, _| window.debug_a11y_tree_json());
    serde_json::from_str(&json.expect("accessibility tree")).expect("json")
}

/// The focused button as `(element id, label)`, or `None` in a text field.
fn focused(vcx: &mut VisualTestContext) -> Option<(String, String)> {
    let tree = accessibility_tree(vcx);
    let node = &tree["nodes"][tree["gpui_focus"].as_str()?];
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    Some((text(&node["element_id"]), text(&node["aria"]["label"])))
}

/// Presses Tab until the button whose id contains `id` has focus.
fn tab_to(vcx: &mut VisualTestContext, id: &str) {
    for _ in 0..MAX_STOPS {
        press(vcx, "tab");
        if focused(vcx).is_some_and(|(at, _)| at.contains(id)) {
            return;
        }
    }
    panic!("Tab never reached {id}");
}

fn context(cx: &mut TestAppContext) -> (WindowHandle<WingsWorkspace>, VisualTestContext) {
    let win = open(cx, "transcript-rich-dark");
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.simulate_accessibility_activation();
    vcx.simulate_mouse_move(
        gpui::point(wings_ui::scale::px(2.0), wings_ui::scale::px(2.0)),
        None,
        gpui::Modifiers::default(),
    );
    vcx.run_until_parked();
    (win, vcx)
}

#[gpui::test]
fn tab_walks_sidebar_then_pinned_prompt_then_replies_then_composer(cx: &mut TestAppContext) {
    let (win, mut vcx) = context(cx);
    let mut stops: Vec<(String, String)> = Vec::new();
    loop {
        press(&mut vcx, "tab");
        let in_composer = win.update(&mut vcx, |ws, window, cx| {
            gpui::Focusable::focus_handle(ws.composer_input.read(cx), cx).is_focused(window)
        });
        let stop = focused(&mut vcx);
        if in_composer.unwrap() {
            let name = stop.map(|(_, name)| name);
            assert_eq!(name.as_deref(), Some(strings::COMPOSER_MESSAGE));
            break;
        }
        // A nameless button is one a screen reader cannot tell.
        let Some(stop) = stop.filter(|(_, name)| !name.is_empty()) else {
            panic!("no name after {:?}", stops.last());
        };
        stops.push(stop);
        assert!(
            stops.len() < MAX_STOPS,
            "Tab must come back to the composer"
        );
    }
    let chat = stops.iter().position(|(id, _)| id.contains("sticky-msg-"));
    let (sidebar, chat) = stops.split_at(chat.expect("chat buttons"));
    // The agent cards' own controls are stops in the sidebar too, beside the chat rows' menus.
    let (rows, cards): (Vec<_>, Vec<_>) = sidebar
        .iter()
        .partition(|(id, _)| id.contains("sidebar-more"));
    assert!(rows.len() > 3 && !cards.is_empty());
    let row_name = format!("{}: ", strings::SIDEBAR_ROW_SESSION_ACTIONS);
    assert!(rows.iter().all(|(_, name)| name.starts_with(&row_name)));

    // The prompt is pinned over its own row, so only the pinned copy may take focus.
    assert!(chat[..3].iter().all(|(id, _)| id.contains("sticky-msg-")));
    let names: Vec<_> = chat.iter().map(|(_, name)| name.as_str()).collect();
    let want = [
        strings::ASSISTANT_THREAD_REPLY,
        strings::ASSISTANT_THREAD_EDIT_MESSAGE,
        strings::ASSISTANT_THREAD_COPY,
        "Worked for 27m",
        strings::ASSISTANT_TOOL_COPY_CODE,
        strings::ASSISTANT_THREAD_REPLY,
        strings::ASSISTANT_THREAD_BRANCH_NEW_CHAT,
        strings::ASSISTANT_THREAD_COPY,
        strings::ASSISTANT_THREAD_COPY_FULL_RESPONSE,
        strings::ASSISTANT_THREAD_READ_ALOUD,
        strings::ASSISTANT_THREAD_REFRESH,
        strings::COMPOSER_ADD_FILES_OR_LINKS,
    ];
    assert_eq!(names, want);

    // Walk the same controls back from the message box to the pinned prompt.
    for stop in chat.iter().rev() {
        press(&mut vcx, "shift-tab");
        assert_eq!(focused(&mut vcx).as_ref(), Some(stop));
    }
}

#[gpui::test]
fn work_buttons_with_the_same_name_toggle_only_the_focused_turn(cx: &mut TestAppContext) {
    use wings_transcript::model::{MessageRole, ToolCallItem, TranscriptMessage};

    let (win, mut vcx) = context(cx);
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.transcript.messages = ["first", "second"]
            .into_iter()
            .flat_map(|id| {
                [
                    TranscriptMessage {
                        role: MessageRole::User,
                        id: format!("ask-{id}"),
                        content: id.into(),
                        ..Default::default()
                    },
                    TranscriptMessage {
                        id: id.into(),
                        tool_calls: vec![ToolCallItem {
                            id: format!("read-{id}"),
                            name: "read_file".into(),
                            title: "Read lib.rs".into(),
                            run_label: Some("Explored lib.rs".into()),
                            duration_label: Some("2s".into()),
                            summary_lines: vec![id.into()],
                            ..Default::default()
                        }],
                        ..Default::default()
                    },
                ]
            })
            .collect();
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();

    let ids = ["turn-work-summary-1-first", "turn-work-summary-3-second"];
    // Open both, then close the first while the second stays open.
    for (index, key, expected) in [
        (0, "enter", [true, false]),
        (1, "space", [true, true]),
        (0, "space", [false, true]),
        (1, "enter", [false, false]),
    ] {
        tab_to(&mut vcx, ids[index]);
        let handle = vcx.update(|window, cx| window.focused(cx).unwrap());
        press(&mut vcx, key);
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();
        assert!(vcx.update(|window, _| handle.is_focused(window)));
        let tree = accessibility_tree(&mut vcx);
        let node = &tree["nodes"][tree["gpui_focus"].as_str().unwrap()];
        assert!(node["element_id"].as_str().unwrap().contains(ids[index]));
        assert_eq!(node["aria"]["role"], "Button");
        assert_eq!(node["aria"]["label"], "Explored lib.rs · 2s");
        assert_eq!(node["aria"]["expanded"], expected[index]);
        let open = win
            .read_with(&vcx, |ws, _| {
                let messages = &ws.workspace.transcript.messages;
                [messages[1].work_open, messages[3].work_open]
            })
            .unwrap();
        assert_eq!(open, expected);
    }
}

#[gpui::test]
fn focus_shows_the_reply_bar_and_the_key_runs_its_action(cx: &mut TestAppContext) {
    let (win, mut vcx) = context(cx);
    press(&mut vcx, "escape");
    assert!(vcx.debug_bounds("aui_user-reply-action").is_none());
    tab_to(&mut vcx, "-regenerate");
    assert!(vcx.debug_bounds("aui_user-reply-action").is_some());

    // Back over Read aloud and Copy full response to Copy.
    for _ in 0..3 {
        press(&mut vcx, "shift-tab");
    }
    press(&mut vcx, "enter");
    let copied = vcx.read_from_clipboard().and_then(|item| item.text());
    let sent = |ws: &WingsWorkspace| {
        let last = ws.workspace.transcript.messages.last();
        last.map(|m| m.content.clone())
    };
    let reply = win.read_with(&vcx, |ws, _| sent(ws)).expect("workspace");
    assert!(copied.is_some() && copied == reply);
}

#[gpui::test]
fn space_on_a_chat_row_opens_its_menu_beside_the_button(cx: &mut TestAppContext) {
    let (win, mut vcx) = context(cx);
    tab_to(&mut vcx, "sidebar-more");
    press(&mut vcx, "space");
    let at = win
        .read_with(&vcx, |ws, _| {
            let menu = ws.workspace.sidebar.context_menu.as_ref();
            menu.map(|m| m.anchor)
        })
        .expect("workspace")
        .expect("menu open");
    let row = vcx.debug_bounds("sidebar-chat-row-chat-pin-1");
    let row = row.expect("first chat row");
    assert!(row.contains(&at), "{at:?} is outside {row:?}");
    assert!(at.x > row.center().x, "the menu opens at the button");
}

#[gpui::test]
fn tab_stays_put_behind_an_open_dialog(cx: &mut TestAppContext) {
    let (win, mut vcx) = context(cx);
    win.update(&mut vcx, |ws, window, cx| {
        ws.begin_delete_session("chat-pin-1", window, cx);
        assert!(ws.delete.is_some());
    })
    .expect("workspace");
    vcx.run_until_parked();
    let before = focused(&mut vcx);
    press(&mut vcx, "tab");
    assert_eq!(focused(&mut vcx), before);
}

#[gpui::test]
fn the_voice_options_open_by_key_and_a_click_leaves_the_text_focused(cx: &mut TestAppContext) {
    use wings_composer::model::ComposerMenu;

    let (win, mut vcx) = context(cx);
    let state = |vcx: &mut VisualTestContext| {
        let state = win.update(vcx, |ws, window, cx| {
            let input = gpui::Focusable::focus_handle(ws.composer_input.read(cx), cx);
            let open = ws.workspace.composer.open_menu == ComposerMenu::Voice;
            (open, input.is_focused(window))
        });
        state.unwrap()
    };
    win.update(&mut vcx, |ws, window, cx| {
        let input = gpui::Focusable::focus_handle(ws.composer_input.read(cx), cx);
        window.focus(&input, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    let ring = |vcx: &mut VisualTestContext| {
        let arrow = vcx.debug_bounds("portal-composer-voice-toggle").unwrap();
        win.update(vcx, |ws, w, _| {
            let center = arrow.center().scale(w.scale_factor());
            w.painted_quads().iter().any(|q| {
                q.bounds.contains(&center)
                    && q.border_color == ws.theme.focus_ring()
                    && q.border_widths.top.as_f32() > 0.
            })
        })
        .unwrap()
    };
    // Mouse-down on the arrow preserves the editor as opener. Only the *open*
    // menu blocks the box; the second click must give it back the keyboard.
    for open in [true, false] {
        let arrow = vcx.debug_bounds("portal-composer-voice-toggle").unwrap();
        vcx.simulate_click(arrow.center(), gpui::Modifiers::none());
        vcx.run_until_parked();
        assert_eq!(state(&mut vcx), (open, !open));
    }
    assert!(!ring(&mut vcx));
    tab_to(&mut vcx, "composer-voice-toggle");
    assert!(ring(&mut vcx));
    press(&mut vcx, "space");
    assert_eq!(state(&mut vcx), (true, false));
    press(&mut vcx, "escape");
    assert!(!state(&mut vcx).0);
    let editor = vcx.debug_bounds("composer-rich-input").expect("editor");
    vcx.simulate_click(editor.center(), gpui::Modifiers::none());
    vcx.simulate_mouse_move(
        gpui::point(gpui::px(2.), gpui::px(2.)),
        None,
        gpui::Modifiers::none(),
    );
    vcx.run_until_parked();
    assert_eq!(state(&mut vcx), (false, true));
    assert_eq!(focused(&mut vcx).unwrap().1, strings::COMPOSER_MESSAGE);
    assert!(!ring(&mut vcx));
    let draft = |v: &VisualTestContext| {
        win.read_with(v, |ws, cx| ws.composer_input.read(cx).text().to_owned())
            .unwrap()
    };
    let before = draft(&vcx);
    vcx.simulate_input("q");
    let after = draft(&vcx);
    assert_eq!(after.len(), before.len() + 1);
    assert!(after.contains('q'));
    assert_eq!(state(&mut vcx), (false, true));
    assert!(!ring(&mut vcx));
}

#[gpui::test]
fn status_bar_items_are_named_and_open_with_the_keyboard(cx: &mut TestAppContext) {
    use wings_shell::chip_menu::ChipMenuKind;
    let (win, mut vcx) = context(cx);
    for (id, name, kind) in [
        (
            "portal-status-bar-cwd",
            strings::SHELL_STATUSBAR_TOGGLE_WORKSPACE,
            ChipMenuKind::Workspace,
        ),
        (
            "portal-status-bar-approval-mode",
            strings::SHELL_STATUSBAR_TOGGLE_APPROVAL_MODE,
            ChipMenuKind::Approval,
        ),
    ] {
        tab_to(&mut vcx, id);
        assert_eq!(focused(&mut vcx).unwrap().1, name);
        press(&mut vcx, "enter");
        let open = win.update(&mut vcx, |ws, _, _| {
            ws.shell.open_chip_menu().map(|menu| menu.kind)
        });
        assert_eq!(open.unwrap(), Some(kind));
        press(&mut vcx, "escape");
        assert!(focused(&mut vcx).unwrap().0.contains(id), "back on {id}");
    }
    tab_to(&mut vcx, "portal-status-bar-toggle");
    press(&mut vcx, "enter");
    let open = win.update(&mut vcx, |ws, _, _| ws.shell.status_bar_open);
    assert!(!open.unwrap());
}
