//! Mounted GPUI and unit tests for Finding #2 (type-to-focus into the active composer).

use gpui::{
    EntityInputHandler, Focusable, KeyDownEvent, Keystroke, Modifiers, PlatformInput,
    TestAppContext, VisualTestContext, WindowHandle, point, px, size,
};
use serde_json::json;
use tokio::sync::mpsc::unbounded_channel;
use wings_composer::model::ComposerMenu;
use wings_protocol::core::{ApprovalFacts, ClarifyQuestionItem, Client, Phase};
use wings_shell::model::{NavDestination, ShellAction};
use wings_sidebar::group_chat_section::{GroupChatAction, GroupChatRow};
use wings_transcript::model::{
    ApprovalCardModel, ClarifyCardModel, MessageRole, TranscriptMessage,
};

use super::composer_focus::type_to_focus_char;
use super::tests::msg;
use crate::bootstrap::install_app_menus;
use crate::delete_modal::DeleteSessionState;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::rename_modal::RenameSessionState;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::workspace_mutations::group_chat_glue::handle_group_action;
use crate::{RuntimeOptions, install_test_guards};

type Win = WindowHandle<WingsWorkspace>;

fn open_ws(
    cx: &mut TestAppContext,
    messages: Vec<TranscriptMessage>,
    with_menus: bool,
) -> (Win, VisualTestContext) {
    install_test_guards();
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        if with_menus {
            install_app_menus(cx);
        }
        crate::keymap_glue::install(cx);
    });
    let win = cx.add_window(|_, cx| {
        let mut lw = LoadedWorkspace::empty(Some("fixture".into()));
        lw.create_new_chat(None);
        lw.transcript.messages = messages.into();
        WingsWorkspace::from_loaded(lw, ConnectionMode::Fixture, RuntimeOptions::default(), cx)
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.simulate_resize(size(px(1280.0), px(820.0)));
    win.update(&mut vcx, |ws, w, cx| {
        w.activate_window();
        w.focus(&ws.focus.clone(), cx);
    })
    .expect("activate fixture window");
    vcx.run_until_parked();
    (win, vcx)
}

fn send(win: Win, vcx: &mut VisualTestContext, spec: &str) {
    let os = vcx.update(|_, cx| cx.platform_info().os);
    vcx.dispatch_keystroke(win.into(), Keystroke::parse_with_os(spec, os).unwrap());
    vcx.run_until_parked();
}

fn send_event(_win: Win, vcx: &mut VisualTestContext, event: KeyDownEvent) {
    let _ = vcx.update(|w, cx| w.dispatch_event(PlatformInput::KeyDown(event), cx));
    vcx.run_until_parked();
}

fn composer_snap(win: Win, vcx: &mut VisualTestContext) -> (bool, String, String) {
    win.update(vcx, |ws, w, cx| {
        (
            ws.composer_input.focus_handle(cx).is_focused(w),
            ws.composer_input.read(cx).text().to_owned(),
            ws.workspace.composer.text.clone(),
        )
    })
    .expect("read composer")
}

fn focus_root(win: Win, vcx: &mut VisualTestContext) {
    win.update(vcx, |ws, w, cx| {
        w.focus(&ws.focus.clone(), cx);
    })
    .expect("focus root");
    vcx.run_until_parked();
}

#[test]
fn composer_focus_type_char_filters_modifiers_controls_dead_and_ime() {
    let kd = |key: &str, key_char: Option<&str>, modifiers: Modifiers| KeyDownEvent {
        keystroke: Keystroke {
            modifiers,
            key: key.into(),
            key_char: key_char.map(str::to_owned),
        },
        is_held: false,
        prefer_character_input: false,
    };
    let none = Modifiers::none();
    assert_eq!(type_to_focus_char(&kd("h", Some("h"), none)), Some("h"));
    assert_eq!(
        type_to_focus_char(&kd("h", Some("H"), Modifiers::shift())),
        Some("H")
    );
    assert_eq!(
        type_to_focus_char(&kd("?", Some("?"), Modifiers::shift())),
        Some("?")
    );
    assert_eq!(type_to_focus_char(&kd("5", Some("5"), none)), Some("5"));
    assert_eq!(type_to_focus_char(&kd("space", Some(" "), none)), Some(" "));
    assert_eq!(type_to_focus_char(&kd("é", Some("é"), none)), Some("é"));

    // Control characters and named keys (macOS GPUI sets key_char for Tab/Enter).
    assert_eq!(type_to_focus_char(&kd("enter", Some("\n"), none)), None);
    assert_eq!(type_to_focus_char(&kd("tab", Some("\t"), none)), None);
    assert_eq!(type_to_focus_char(&kd("escape", None, none)), None);
    assert_eq!(
        type_to_focus_char(&kd("backspace", Some("\x08"), none)),
        None
    );
    assert_eq!(type_to_focus_char(&kd("down", None, none)), None);

    // Option/Alt (macOS Option characters), Cmd, Ctrl, AltGr, Fn.
    assert_eq!(
        type_to_focus_char(&kd("a", Some("å"), Modifiers::alt())),
        None
    );
    assert_eq!(
        type_to_focus_char(&kd("a", Some("a"), Modifiers::control())),
        None
    );
    assert_eq!(
        type_to_focus_char(&kd("a", Some("a"), Modifiers::command())),
        None
    );
    assert_eq!(
        type_to_focus_char(&kd(
            "2",
            Some("@"),
            Modifiers {
                control: true,
                alt: true,
                ..none
            }
        )),
        None
    );
    assert_eq!(
        type_to_focus_char(&kd("a", Some("a"), Modifiers::function())),
        None
    );

    // Dead keys, IME, empty/missing key_char, multi-char, prefer_character_input.
    assert_eq!(type_to_focus_char(&kd("dead", Some("´"), none)), None);
    assert_eq!(type_to_focus_char(&kd("Dead", Some("`"), none)), None);
    assert_eq!(type_to_focus_char(&kd("Process", Some("a"), none)), None);
    assert_eq!(
        type_to_focus_char(&kd("Unidentified", Some("a"), none)),
        None
    );
    assert_eq!(type_to_focus_char(&kd("a", None, none)), None);
    assert_eq!(type_to_focus_char(&kd("space", None, none)), None);
    assert_eq!(type_to_focus_char(&kd("a", Some(""), none)), None);
    assert_eq!(type_to_focus_char(&kd("a", Some("ab"), none)), None);
    let mut pref = kd("a", Some("a"), none);
    pref.prefer_character_input = true;
    assert_eq!(type_to_focus_char(&pref), None);
}

#[gpui::test]
fn composer_focus_type_no_lost_or_doubled_letter_and_appends_at_end(cx: &mut TestAppContext) {
    let (win, mut vcx) = open_ws(cx, vec![], true);
    send(win, &mut vcx, "h");
    send(win, &mut vcx, "i");
    assert_eq!(
        composer_snap(win, &mut vcx),
        (true, "hi".into(), "hi".into())
    );

    // Uppercase and punctuation on unfocused root.
    focus_root(win, &mut vcx);
    send(win, &mut vcx, "!");
    assert_eq!(
        composer_snap(win, &mut vcx),
        (true, "hi!".into(), "hi!".into())
    );

    // Existing draft with caret at 0: first typed letter and soft `/` append at end.
    win.update(&mut vcx, |ws, w, cx| {
        ws.composer_input.update(cx, |i, cx| {
            i.set_text("hello", cx);
            i.set_cursor_offset(0, cx);
        });
        ws.workspace.composer.text = "hello".into();
        w.focus(&ws.focus.clone(), cx);
    })
    .unwrap();
    vcx.run_until_parked();
    send(win, &mut vcx, "z");
    assert_eq!(
        composer_snap(win, &mut vcx),
        (true, "helloz".into(), "helloz".into())
    );

    win.update(&mut vcx, |ws, w, cx| {
        ws.composer_input
            .update(cx, |i, cx| i.set_cursor_offset(2, cx));
        w.focus(&ws.focus.clone(), cx);
    })
    .unwrap();
    vcx.run_until_parked();
    send(win, &mut vcx, "/");
    assert_eq!(
        composer_snap(win, &mut vcx),
        (true, "helloz/".into(), "helloz/".into())
    );

    // Existing selection inside unfocused draft is preserved; new char appends at end.
    win.update(&mut vcx, |ws, w, cx| {
        ws.composer_input.update(cx, |i, _| i.select_all());
        w.focus(&ws.focus.clone(), cx);
    })
    .unwrap();
    vcx.run_until_parked();
    send(win, &mut vcx, "x");
    assert_eq!(
        composer_snap(win, &mut vcx),
        (true, "helloz/x".into(), "helloz/x".into())
    );

    // Key repeat (`is_held: true`) matches Desktop `typeToFocusChar` (no repeat suppression).
    focus_root(win, &mut vcx);
    send_event(
        win,
        &mut vcx,
        KeyDownEvent {
            keystroke: Keystroke::parse("r").unwrap().with_simulated_ime(),
            is_held: true,
            prefer_character_input: false,
        },
    );
    assert_eq!(
        composer_snap(win, &mut vcx),
        (true, "helloz/xr".into(), "helloz/xr".into())
    );
}

#[gpui::test]
fn composer_focus_type_space_types_on_root_and_preserves_scroll(cx: &mut TestAppContext) {
    let long: Vec<TranscriptMessage> = (0..30)
        .map(|i| {
            msg(
                &format!("m{i}"),
                MessageRole::Assistant,
                &format!("Line {i}\n{}", "word ".repeat(30)),
            )
        })
        .collect();
    let (win, mut vcx) = open_ws(cx, long, true);
    for _ in 0..2 {
        let _ = vcx.refresh();
        vcx.run_until_parked();
    }
    let before_y = win
        .update(&mut vcx, |ws, _, _| {
            ws.transcript_scroll.set_offset(point(px(0.0), px(-40.0)));
            ws.transcript_scroll.offset().y
        })
        .unwrap();
    // Space on unfocused root types " " into the composer without jumping scroll.
    send(win, &mut vcx, "space");
    let after = win
        .update(&mut vcx, |ws, w, cx| {
            (
                ws.composer_input.focus_handle(cx).is_focused(w),
                ws.composer_input.read(cx).text().to_owned(),
                ws.transcript_scroll.offset().y,
            )
        })
        .unwrap();
    assert_eq!(after, (true, " ".into(), before_y));

    // Clicking transcript returns focus to root; next letter types into composer.
    let bounds = win
        .read_with(&vcx, |ws, _| {
            ws.workspace
                .transcript
                .selection
                .debug_block_bounds()
                .into_iter()
                .map(|(_, _, b)| b)
                // Avoid the macOS top drag strip (start_window_move is unimplemented in TestWindow).
                .find(|b| b.center().y > px(160.0))
        })
        .unwrap()
        .expect("transcript message bounds");
    vcx.simulate_click(bounds.center(), Modifiers::none());
    vcx.run_until_parked();
    send(win, &mut vcx, "q");
    assert_eq!(
        composer_snap(win, &mut vcx),
        (true, " q".into(), " q".into())
    );
}

#[gpui::test]
fn composer_focus_type_respects_bound_shortcuts_and_clarify_and_approval(cx: &mut TestAppContext) {
    let (win, mut vcx) = open_ws(cx, vec![], true);
    let (dark0, rail0) = win
        .read_with(&vcx, |ws, _| (ws.theme.is_dark(), ws.shell.rail_collapsed))
        .unwrap();

    // Shift+X is bound to appearance.toggleMode; bare `[` folds the left rail.
    send(win, &mut vcx, "shift-x");
    send(win, &mut vcx, "[");
    let (dark1, rail1) = win
        .read_with(&vcx, |ws, _| (ws.theme.is_dark(), ws.shell.rail_collapsed))
        .unwrap();
    assert_ne!(dark0, dark1);
    assert_ne!(rail0, rail1);
    assert_eq!(composer_snap(win, &mut vcx), (false, "".into(), "".into()));

    // Approval card: only Enter/Escape are approval shortcuts (no digit shortcuts);
    // printable letters and digits route to the composer (matching Desktop approval-keys.ts:55).
    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace.transcript.messages = vec![TranscriptMessage {
            id: "a1".into(),
            role: MessageRole::Assistant,
            approval: Some(ApprovalCardModel {
                id: "ap-1".into(),
                facts: ApprovalFacts::from_payload(&json!({
                    "command": "ls",
                    "choices": ["once", "deny"],
                })),
                ..Default::default()
            }),
            ..Default::default()
        }]
        .into();
        w.focus(&ws.focus.clone(), cx);
    })
    .unwrap();
    vcx.run_until_parked();
    send(win, &mut vcx, "1");
    assert_eq!(composer_snap(win, &mut vcx), (true, "1".into(), "1".into()));

    // Clarify card with 2 choices (+ Other = 3 rows): 1/2/3 and a/b/c belong to clarify;
    // 4 and h fall through to type-to-focus.
    win.update(&mut vcx, |ws, w, cx| {
        ws.composer_input.update(cx, |i, cx| i.clear(cx));
        ws.workspace.composer.text.clear();
        ws.workspace.transcript.messages = vec![TranscriptMessage {
            id: "c1".into(),
            role: MessageRole::Assistant,
            clarify: Some(ClarifyCardModel {
                id: "cl-1".into(),
                prompt: "Pick".into(),
                questions: vec![ClarifyQuestionItem {
                    qid: "q1".into(),
                    question: "Which?".into(),
                    choices: vec!["One".into(), "Two".into()],
                    multi_select: false,
                }],
            }),
            ..Default::default()
        }]
        .into();
        w.focus(&ws.focus.clone(), cx);
    })
    .unwrap();
    vcx.run_until_parked();
    send(win, &mut vcx, "1");
    assert_eq!(composer_snap(win, &mut vcx), (false, "".into(), "".into()));
    send(win, &mut vcx, "h");
    assert_eq!(composer_snap(win, &mut vcx), (true, "h".into(), "h".into()));
}

#[gpui::test]
fn composer_focus_type_blocked_by_fields_overlays_pages_and_edit(cx: &mut TestAppContext) {
    let (win, mut vcx) = open_ws(cx, vec![], true);
    let assert_ignored = |win: Win, vcx: &mut VisualTestContext, label: &str| {
        send(win, vcx, "h");
        assert_eq!(
            composer_snap(win, vcx),
            (false, "".into(), "".into()),
            "should block type-to-focus: {label}"
        );
    };

    // Other focused inputs & a detached/unmounted handle outside `ws.focus` (fail-closed).
    let other_focus = win
        .update(&mut vcx, |ws, w, cx| {
            let h = cx.focus_handle();
            ws.find.input.update(cx, |_, cx| cx.notify());
            w.focus(&ws.find.input.focus_handle(cx), cx);
            h
        })
        .unwrap();
    vcx.run_until_parked();
    assert_ignored(win, &mut vcx, "find input");

    for (label, pick) in [
        ("url input", 0u8),
        ("gateway input", 1),
        ("clarify input", 2),
        ("prompts input", 3),
        ("rename input", 4),
        ("arbitrary control handle", 5),
    ] {
        let foreign = other_focus.clone();
        win.update(&mut vcx, |ws, w, cx| {
            let h = match pick {
                0 => ws.browser_pane.url_input.focus_handle(cx),
                1 => ws.gateway_input.focus_handle(cx),
                2 => ws.clarify_input.focus_handle(cx),
                3 => ws.prompts.input.focus_handle(cx),
                4 => ws.rename_input.focus_handle(cx),
                _ => foreign,
            };
            w.focus(&h, cx);
        })
        .unwrap();
        vcx.run_until_parked();
        assert_ignored(win, &mut vcx, label);
    }

    // Open blocking surfaces with focus on root.
    let reset = |ws: &mut WingsWorkspace| {
        ws.rename = None;
        ws.delete = None;
        ws.first_run.open = false;
        ws.shell.command_palette_open = false;
        ws.shell.notifications_open = false;
        ws.shell.active_nav = NavDestination::Chats;
        ws.workspace.composer.open_menu = ComposerMenu::None;
        ws.workspace.sidebar.filter.menu_open = false;
        ws.workspace.sidebar.search_focused = false;
        ws.prompts.shown = None;
    };
    type Setup = fn(&mut WingsWorkspace);
    let cases: [(&str, Setup); 9] = [
        ("rename modal", |ws| {
            ws.rename = Some(RenameSessionState::new("s1".into(), "A".into()));
        }),
        ("delete modal", |ws| {
            ws.delete = Some(DeleteSessionState::new("s1".into(), "A".into()));
        }),
        ("first run", |ws| {
            ws.first_run.open = true;
            ws.connection_mode = ConnectionMode::Disconnected;
            ws.gateway_url = None;
        }),
        ("command palette", |ws| {
            ws.shell.command_palette_open = true;
        }),
        ("notifications", |ws| {
            ws.shell.notifications_open = true;
        }),
        ("composer menu", |ws| {
            ws.workspace.composer.open_menu = ComposerMenu::More;
        }),
        ("sidebar filter menu", |ws| {
            ws.workspace.sidebar.filter.menu_open = true;
        }),
        ("secondary embedded page", |ws| {
            ws.shell.active_nav = NavDestination::Settings;
        }),
        ("open inline message edit", |ws| {
            ws.prompts.shown = Some(1);
        }),
    ];
    for (label, setup) in cases {
        win.update(&mut vcx, |ws, w, cx| {
            ws.connection_mode = ConnectionMode::Fixture;
            reset(ws);
            setup(ws);
            w.focus(&ws.focus.clone(), cx);
        })
        .unwrap();
        vcx.run_until_parked();
        assert_ignored(win, &mut vcx, label);
    }

    // Active IME marked text on composer_input blocks type-to-focus even if root focused.
    win.update(&mut vcx, |ws, w, cx| {
        ws.connection_mode = ConnectionMode::Fixture;
        reset(ws);
        ws.composer_input.update(cx, |i, cx| {
            i.replace_and_mark_text_in_range(None, "ni", None, w, cx)
        });
        w.focus(&ws.composer_input.focus_handle(cx), cx);
    })
    .unwrap();
    vcx.run_until_parked();
    assert!(
        win.read_with(&vcx, |ws, cx| {
            ws.composer_input.read(cx).marked_range().is_some()
        })
        .unwrap()
    );

    // Mounted Option/Alt, dead key, IME-in-progress, sidebar search, and user-bound shortcut.
    win.update(&mut vcx, |ws, w, cx| {
        ws.composer_input.update(cx, |i, cx| i.clear(cx));
        ws.workspace.composer.text.clear();
        ws.workspace.sidebar.search_focused = true;
        w.focus(&ws.focus.clone(), cx);
    })
    .unwrap();
    vcx.run_until_parked();
    assert_ignored(win, &mut vcx, "sidebar search_focused");

    // Opening the non-editable Files tree: clicking it lets printable keys reach
    // the composer (matching Desktop), while Space stays with the focused pane.
    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace.sidebar.search_focused = false;
        crate::right_panel::open(ws, crate::right_panel::Tool::Files, w, cx);
        w.focus(&ws.focus.clone(), cx);
    })
    .unwrap();
    vcx.run_until_parked();
    if let Some(files) = vcx.debug_bounds("files-pane") {
        vcx.simulate_click(files.center(), Modifiers::none());
        vcx.run_until_parked();
    }
    send(win, &mut vcx, "h");
    assert_eq!(composer_snap(win, &mut vcx), (true, "h".into(), "h".into()));
    win.update(&mut vcx, |ws, _, cx| {
        ws.composer_input.update(cx, |i, cx| i.clear(cx));
        ws.workspace.composer.text.clear();
    })
    .unwrap();

    focus_root(win, &mut vcx);
    for (label, event) in [
        (
            "option+a",
            KeyDownEvent {
                keystroke: Keystroke {
                    modifiers: Modifiers::alt(),
                    key: "a".into(),
                    key_char: Some("å".into()),
                },
                is_held: false,
                prefer_character_input: false,
            },
        ),
        (
            "dead key",
            KeyDownEvent {
                keystroke: Keystroke {
                    modifiers: Modifiers::none(),
                    key: "dead".into(),
                    key_char: Some("´".into()),
                },
                is_held: false,
                prefer_character_input: false,
            },
        ),
        (
            "ime in progress",
            KeyDownEvent {
                keystroke: Keystroke {
                    modifiers: Modifiers::none(),
                    key: "a".into(),
                    key_char: None,
                },
                is_held: false,
                prefer_character_input: false,
            },
        ),
    ] {
        send_event(win, &mut vcx, event);
        assert_eq!(
            composer_snap(win, &mut vcx),
            (false, "".into(), "".into()),
            "should block mounted {label}"
        );
    }
}

#[gpui::test]
fn composer_focus_type_routes_to_group_room_and_respects_lock(cx: &mut TestAppContext) {
    install_test_guards();
    let (tx, _rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.phase = Phase::Online;
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        install_app_menus(cx);
        crate::keymap_glue::install(cx);
        cx.set_global(Pcg(client));
    });
    let win = cx.add_window(|_, cx| {
        let mut lw = LoadedWorkspace::empty(Some("local".into()));
        lw.connection_id = "local".into();
        lw.active_profile = "default".into();
        lw.is_online = true;
        WingsWorkspace::from_loaded(lw, ConnectionMode::Connected, RuntimeOptions::default(), cx)
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let key = "canonical:local:default:r1".to_owned();
    win.update(&mut vcx, |ws, w, cx| {
        w.activate_window();
        ws.group_chats.sidebar.rooms.push(GroupChatRow {
            key: key.clone(),
            room_id: "r1".into(),
            name: "Ops".into(),
            member_count: 2,
            is_canonical: true,
            ..Default::default()
        });
        handle_group_action(ws, GroupChatAction::OpenRoom(key), w, cx);
        let room = ws.group_chats.active_room.as_mut().expect("active room");
        room.journal_restored = false;
        w.focus(&ws.focus.clone(), cx);
    })
    .unwrap();
    vcx.run_until_parked();

    // Locked room (journal not restored): never leaks into 1:1 composer or room draft.
    send(win, &mut vcx, "x");
    assert_eq!(composer_snap(win, &mut vcx), (false, "".into(), "".into()));
    let room_text = win
        .read_with(&vcx, |ws, _| {
            ws.group_chats.active_room.as_ref().unwrap().draft.clone()
        })
        .unwrap();
    assert_eq!(room_text, "");

    // Unlocked canonical room: types into room composer, not 1:1 composer.
    win.update(&mut vcx, |ws, w, cx| {
        ws.group_chats
            .active_room
            .as_mut()
            .unwrap()
            .journal_restored = true;
        w.focus(&ws.focus.clone(), cx);
    })
    .unwrap();
    vcx.run_until_parked();
    send(win, &mut vcx, "y");
    assert_eq!(composer_snap(win, &mut vcx), (false, "".into(), "".into()));
    let (room_focused, room_draft) = win
        .update(&mut vcx, |ws, w, cx| {
            let input = ws.group_chats.room_input().expect("room input");
            (
                input.focus_handle(cx).is_focused(w),
                input.read(cx).text().to_owned(),
            )
        })
        .unwrap();
    assert_eq!((room_focused, room_draft), (true, "y".into()));
}

#[gpui::test]
fn composer_focus_type_isolates_two_windows_and_loading_tab_switch(cx: &mut TestAppContext) {
    install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.phase = Phase::Online;
    client.tabs[0].chat.id = "s1".into();
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        install_app_menus(cx);
        crate::keymap_glue::install(cx);
        cx.set_global(Pcg(client));
    });
    let make_win = |cx: &mut TestAppContext| {
        cx.add_window(|w, cx| {
            let mut ws = WingsWorkspace::new_for_options(RuntimeOptions::default(), w, cx);
            ws.gateway_url = Some("https://gw.example.invalid".into());
            ws.connection_mode = ConnectionMode::Connected;
            ws.project_client_now(cx);
            ws.workspace.transcript.session_loading = true;
            w.focus(&ws.focus.clone(), cx);
            ws
        })
    };
    let win_a = make_win(cx);
    let win_b = make_win(cx);
    let mut vcx_a = VisualTestContext::from_window(win_a.into(), cx);
    let mut vcx_b = VisualTestContext::from_window(win_b.into(), cx);
    vcx_a.update(|w, _| w.activate_window());
    vcx_a.run_until_parked();
    vcx_b.run_until_parked();
    while rx.try_recv().is_ok() {}

    // Typing while chat is still loading in window A updates only window A with 0 outbound commands.
    send(win_a, &mut vcx_a, "k");
    assert_eq!(
        composer_snap(win_a, &mut vcx_a),
        (true, "k".into(), "k".into())
    );
    assert_eq!(
        composer_snap(win_b, &mut vcx_b),
        (false, "".into(), "".into())
    );
    assert!(
        rx.try_recv().is_err(),
        "no outbound requests on type-to-focus"
    );

    // Switching to a new tab in window A does not leak "k" into the new tab.
    win_a
        .update(&mut vcx_a, |ws, w, cx| {
            ws.handle_shell_action(ShellAction::NewTab, w, cx);
        })
        .unwrap();
    vcx_a.run_until_parked();
    let new_tab_text = win_a
        .read_with(&vcx_a, |ws, cx| {
            ws.composer_input.read(cx).text().to_owned()
        })
        .unwrap();
    assert_eq!(new_tab_text, "");
}

#[gpui::test]
fn composer_focus_type_on_clicked_sidebar_row_allows_letters_not_space(cx: &mut TestAppContext) {
    install_test_guards();
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        install_app_menus(cx);
        crate::keymap_glue::install(cx);
    });
    let loaded = LoadedWorkspace::from_value(&json!({
        "meta": {"host": {"connection_id": "m1"}},
        "agents": [{"name": "default", "is_default": true}],
        "sessions": [{"id": "harbor", "profile": "default", "title": "Harbor", "source": "desktop"}]
    }))
    .unwrap();
    let win = cx.open_window(size(px(1280.0), px(700.0)), |_, cx| {
        WingsWorkspace::from_loaded(
            loaded,
            ConnectionMode::Fixture,
            RuntimeOptions::default(),
            cx,
        )
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        w.activate_window();
        ws.shell.sidebar_open = true;
        ws.focus_composer(w, cx);
    })
    .unwrap();
    vcx.simulate_accessibility_activation();
    vcx.run_until_parked();
    let row = vcx
        .debug_bounds("sidebar-chat-row-harbor")
        .expect("sidebar row bounds");
    vcx.simulate_click(row.center(), Modifiers::none());
    vcx.run_until_parked();
    let on_row = vcx.update(|w, cx| wings_sidebar::row_gestures::clicked_row_focused(w, cx));
    assert!(on_row, "clicking sidebar row should focus it");
    send(win, &mut vcx, "space");
    assert_eq!(composer_snap(win, &mut vcx), (false, "".into(), "".into()));
    send(win, &mut vcx, "m");
    assert_eq!(composer_snap(win, &mut vcx), (true, "m".into(), "m".into()));
}
