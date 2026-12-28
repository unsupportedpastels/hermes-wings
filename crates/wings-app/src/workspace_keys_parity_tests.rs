use super::primary_cmd_mod;
use crate::delete_modal::DeleteSessionState;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal, register_globals};
use crate::rename_modal::RenameSessionState;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};
use gpui::{
    BorrowAppContext, Focusable, KeyDownEvent, Keystroke, Modifiers, OperatingSystem,
    VisualTestContext,
};
use tokio::sync::mpsc::unbounded_channel;
use wings_composer::model::{ComposerAction, ComposerMenu};
use wings_protocol::api::Command;
use wings_protocol::core::{Client, Phase, Session};
use wings_shell::model::NavDestination::{Chats, Settings};
use wings_shell::model::ShellAction;
use wings_sidebar::model::SidebarAction;
use wings_transcript::model::{
    ApprovalCardModel, ClarifyCardModel, MessageRole, TranscriptMessage,
};

fn open_fixture(
    cx: &mut gpui::TestAppContext,
) -> (gpui::WindowHandle<WingsWorkspace>, VisualTestContext) {
    let win = cx.add_window(|_, cx| {
        let mut ws = LoadedWorkspace::empty(Some("fixture".into()));
        ws.create_new_chat(None);
        WingsWorkspace::from_loaded(ws, ConnectionMode::Fixture, RuntimeOptions::default(), cx)
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        w.activate_window();
        w.focus(&ws.focus.clone(), cx);
    })
    .expect("activate fixture window");
    vcx.run_until_parked();
    (win, vcx)
}

fn send_spec(
    win: gpui::WindowHandle<WingsWorkspace>,
    vcx: &mut VisualTestContext,
    os: OperatingSystem,
    spec: &str,
) {
    let ks = Keystroke::parse_with_os(spec, os).expect("valid keystroke");
    vcx.dispatch_keystroke(win.into(), ks);
    vcx.run_until_parked();
}

fn held_event(os: OperatingSystem, spec: &str, is_held: bool) -> KeyDownEvent {
    KeyDownEvent {
        keystroke: Keystroke::parse_with_os(spec, os).expect("valid keystroke"),
        is_held,
        prefer_character_input: false,
    }
}

#[test]
fn delete_modal_prompt_text_handles_named_and_blank() {
    install_test_guards();
    assert_eq!(
        DeleteSessionState::new("s-1".into(), "  Release  ".into()).prompt_text(),
        "Delete \u{201c}Release\u{201d}? This cannot be undone."
    );
    assert_eq!(
        DeleteSessionState::new("s-2".into(), "   ".into()).prompt_text(),
        "Delete this chat? This cannot be undone."
    );
}

#[gpui::test]
fn live_attachments_stage_remove_and_live_delete_cleans_up(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let dir = std::env::temp_dir().join(format!("wings-live-att-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("mkdir");
    let (f1, f2) = (dir.join("a.txt"), dir.join("b.png"));
    std::fs::write(&f1, b"hello").expect("write f1");
    let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01";
    std::fs::write(&f2, png).expect("write f2");
    let (wire_tx, mut wire_rx) = unbounded_channel();
    use ProtocolClientGlobal as Pcg;
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        let mut client = Client::new(wire_tx);
        client.phase = Phase::Online;
        (client.tabs[0].chat.id, client.tabs[0].chat.stored) = ("sess-1".into(), "sess-1".into());
        client.sessions.push(Session {
            id: "sess-1".into(),
            title: "Live".into(),
            detail: String::new(),
            busy: false,
            active_at: 0.0,
        });
        cx.set_global(Pcg(client));
    });
    let (opts, mode) = (RuntimeOptions::default(), ConnectionMode::Connected);
    let win = cx.add_window(|_, cx| {
        let ws = LoadedWorkspace::empty(Some("http://127.0.0.1:8642".into()));
        WingsWorkspace::from_loaded(ws, mode, opts, cx)
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, _, cx| {
        let vid = cx.global::<Pcg>().0.tabs[0].view_id;
        ws.stage_live_attachments(vid, vec![f1.clone(), f2.clone()], cx);
    })
    .expect("stage files");
    for _ in 0..3_000 {
        let ready = win
            .update(&mut vcx, |ws, _, cx| {
                let _ = cx.update_global::<Pcg, _>(|g, _| g.0.poll_files());
                ws.sync_live_attachments(cx);
                ws.workspace.composer.attachments.len() == 2
            })
            .expect("poll staged");
        if ready {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let cmds: Vec<_> = std::iter::from_fn(|| wire_rx.try_recv().ok()).collect();
    assert!(
        cmds.iter()
            .any(|c| matches!(c, Command::Rpc { method, .. } if method == "file.attach"))
    );
    win.update(&mut vcx, |ws, _, cx| {
        assert_eq!(ws.workspace.composer.attachments.len(), 2);
        assert_eq!(ws.workspace.composer.attachments[0].label, "a.txt");
        assert!(ws.workspace.composer.attachments[1].is_image);
        let first_id = ws.workspace.composer.attachments[0].id.clone();
        ws.handle_composer_action(ComposerAction::RemoveAttachment(first_id), cx);
        assert_eq!(cx.global::<Pcg>().0.files.items().len(), 1);
        assert_eq!(ws.workspace.composer.attachments[0].label, "b.png");
        // Live submit sends staged attachment rather than silently clearing it.
        ws.submit_composer_draft(cx);
        assert_eq!(cx.global::<Pcg>().0.files.items().len(), 1);
        // Live delete retires session, clears cache, and closes matching tab.
        ws.apply_live_session_delete("default", "sess-1", cx);
        let c = &cx.global::<Pcg>().0;
        assert!(c.sessions.is_empty() && c.tabs[0].chat.stored.is_empty());
    })
    .expect("verify remove, submit, delete");
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn cmd_f_stays_on_settings_and_opens_search_on_chats(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let os = cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        cx.platform_info().os
    });
    let win = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Fixture,
            RuntimeOptions::default(),
            cx,
        )
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let f_key = Keystroke::parse_with_os("secondary-f", os).unwrap();
    win.update(&mut vcx, |ws, w, cx| {
        w.activate_window();
        w.focus(&ws.focus.clone(), cx);
        (ws.shell.active_nav, ws.shell.sidebar_open) = (Settings, false);
    })
    .unwrap();
    vcx.dispatch_keystroke(win.into(), f_key.clone());
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, _, _| {
        assert_eq!(ws.shell.active_nav, Settings);
        assert!(
            !ws.shell.sidebar_open
                && !ws.workspace.sidebar.search_focused
                && !ws.workspace.transcript.find.open
        );
        ws.shell.active_nav = Chats;
    })
    .unwrap();
    vcx.dispatch_keystroke(win.into(), f_key);
    vcx.run_until_parked();
    assert!(
        win.update(&mut vcx, |ws, w, cx| ws.workspace.transcript.find.open
            && ws.find.input.read(cx).focus_handle(cx).is_focused(w)
            && !ws.shell.sidebar_open
            && !ws.workspace.sidebar.search_focused)
            .unwrap()
    );
}

#[test]
fn cmd_mod_and_voice_chord_separate_macos_and_non_macos_modifiers() {
    let cmd = Modifiers {
        platform: true,
        ..Modifiers::none()
    };
    let ctrl = Modifiers::control();
    let both = Modifiers {
        platform: true,
        control: true,
        ..Modifiers::none()
    };

    // macOS: Cmd is primary mod; Ctrl (e.g. ctrl+b, ctrl+1..9) does not misfire as Cmd.
    assert!(primary_cmd_mod(cmd, true));
    assert!(!primary_cmd_mod(ctrl, true));
    assert!(!primary_cmd_mod(both, true));
    assert!(!primary_cmd_mod(Modifiers::none(), true));

    // Non-macOS: Ctrl is primary mod; Super/platform does not misfire as Ctrl.
    assert!(primary_cmd_mod(ctrl, false));
    assert!(!primary_cmd_mod(cmd, false));
    assert!(!primary_cmd_mod(both, false));
    assert!(!primary_cmd_mod(Modifiers::none(), false));
}

#[gpui::test]
fn ctrl_pageup_and_pagedown_cycle_tabs_and_ignore_extra_modifiers(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let os = cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        crate::bootstrap::install_app_menus(cx);
        cx.platform_info().os
    });
    let (win, mut vcx) = open_fixture(cx);
    let ids: Vec<String> = win
        .update(&mut vcx, |ws, w, cx| {
            while ws.shell.tabs.len() < 3 {
                ws.start_new_chat(w, cx);
            }
            let ids: Vec<String> = ws.shell.tabs.iter().map(|t| t.id.clone()).collect();
            ws.handle_shell_action(ShellAction::SelectTab(ids[0].clone()), w, cx);
            ids
        })
        .expect("seed tabs");
    let active = |vcx: &VisualTestContext| {
        win.read_with(vcx, |ws, _| ws.shell.active_tab().unwrap().id.clone())
            .expect("active tab")
    };
    for focus_composer in [false, true] {
        win.update(&mut vcx, |ws, w, cx| {
            if focus_composer {
                w.focus(&ws.composer_input.read(cx).focus_handle(cx), cx);
            } else {
                w.focus(&ws.focus.clone(), cx);
            }
        })
        .expect("focus");
        vcx.run_until_parked();
        for ignored in [
            "ctrl-shift-pagedown",
            "ctrl-shift-pageup",
            "cmd-pagedown",
            "cmd-pageup",
            "ctrl-alt-pagedown",
            "pageup",
            "pagedown",
        ] {
            send_spec(win, &mut vcx, os, ignored);
            assert_eq!(active(&vcx), ids[0], "{ignored} switched tab");
        }
        if focus_composer {
            // The caret keeps page keys while typing, as on Desktop.
            send_spec(win, &mut vcx, os, "ctrl-pagedown");
            assert_eq!(active(&vcx), ids[0]);
            continue;
        }
        send_spec(win, &mut vcx, os, "ctrl-pagedown");
        assert_eq!(active(&vcx), ids[1]);
        send_spec(win, &mut vcx, os, "ctrl-pagedown");
        assert_eq!(active(&vcx), ids[2]);
        send_spec(win, &mut vcx, os, "ctrl-pageup");
        assert_eq!(active(&vcx), ids[1]);
        send_spec(win, &mut vcx, os, "ctrl-pageup");
        assert_eq!(active(&vcx), ids[0]);
    }
}

#[gpui::test]
fn mod_shift_m_mod_shift_f_mod_l_and_voice_chord_respect_surface_guards(
    cx: &mut gpui::TestAppContext,
) {
    install_test_guards();
    let os = cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        crate::bootstrap::install_app_menus(cx);
        cx.platform_info().os
    });
    let (win, mut vcx) = open_fixture(cx);

    // mod+shift+m toggles model picker open/closed and clears search_focused; held is ignored.
    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace.sidebar.apply(SidebarAction::FocusSearch);
        ws.handle_key_down(&held_event(os, "secondary-shift-m", true), w, cx);
        assert_eq!(ws.workspace.composer.open_menu, ComposerMenu::None);
    })
    .unwrap();
    send_spec(win, &mut vcx, os, "secondary-shift-m");
    assert!(
        win.read_with(&vcx, |ws, _| {
            ws.workspace.composer.open_menu == ComposerMenu::Model
                && !ws.workspace.sidebar.search_focused
        })
        .unwrap()
    );
    send_spec(win, &mut vcx, os, "secondary-shift-m");
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.workspace.composer.open_menu)
            .unwrap(),
        ComposerMenu::None
    );

    // Blocked on Settings, notifications, and connect card.
    win.update(&mut vcx, |ws, _, _| ws.shell.active_nav = Settings)
        .unwrap();
    send_spec(win, &mut vcx, os, "secondary-shift-m");
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.workspace.composer.open_menu)
            .unwrap(),
        ComposerMenu::None
    );
    win.update(&mut vcx, |ws, _, _| {
        ws.shell.active_nav = Chats;
        ws.shell.notifications_open = true;
    })
    .unwrap();
    send_spec(win, &mut vcx, os, "secondary-shift-m");
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.workspace.composer.open_menu)
            .unwrap(),
        ComposerMenu::None
    );
    win.update(&mut vcx, |ws, _, _| ws.shell.notifications_open = false)
        .unwrap();

    // mod+shift+f expands sidebar and focuses search without wiping an existing query on re-press.
    win.update(&mut vcx, |ws, w, cx| {
        ws.shell.sidebar_open = false;
        w.focus(&ws.composer_input.read(cx).focus_handle(cx), cx);
    })
    .unwrap();
    vcx.run_until_parked();
    send_spec(win, &mut vcx, os, "secondary-shift-f");
    win.update(&mut vcx, |ws, _, _| {
        assert!(ws.shell.sidebar_open && ws.workspace.sidebar.search_focused);
        ws.workspace.sidebar.search_query = "keep".into();
        ws.workspace.sidebar.search_focused = false;
    })
    .unwrap();
    send_spec(win, &mut vcx, os, "secondary-shift-f");
    assert!(
        win.read_with(&vcx, |ws, _| {
            ws.workspace.sidebar.search_focused && ws.workspace.sidebar.search_query == "keep"
        })
        .unwrap()
    );
    // mod+f opens transcript find (blurs sidebar search); Escape closes it.
    send_spec(win, &mut vcx, os, "secondary-f");
    assert!(
        win.read_with(&vcx, |ws, _| {
            ws.workspace.transcript.find.open && !ws.workspace.sidebar.search_focused
        })
        .unwrap()
    );
    send_spec(win, &mut vcx, os, "escape");

    // mod+l focuses composer from root or sidebar search; blocked on Settings, menus, and shift/alt.
    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace.sidebar.apply(SidebarAction::FocusSearch);
        w.focus(&ws.focus.clone(), cx);
    })
    .unwrap();
    vcx.run_until_parked();
    send_spec(win, &mut vcx, os, "secondary-shift-l");
    assert!(
        win.read_with(&vcx, |ws, _| !ws.workspace.composer.focused)
            .unwrap()
    );
    send_spec(win, &mut vcx, os, "secondary-l");
    assert!(
        win.update(&mut vcx, |ws, w, cx| {
            ws.composer_input.read(cx).focus_handle(cx).is_focused(w)
                && !ws.workspace.sidebar.search_focused
        })
        .unwrap()
    );
    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace.composer.open_menu = ComposerMenu::Effort;
        ws.workspace.composer.focused = false;
        w.focus(&ws.focus.clone(), cx);
    })
    .unwrap();
    vcx.run_until_parked();
    send_spec(win, &mut vcx, os, "secondary-l");
    assert!(
        win.read_with(&vcx, |ws, _| !ws.workspace.composer.focused)
            .unwrap()
    );
    win.update(&mut vcx, |ws, _, _| {
        ws.workspace.composer.open_menu = ComposerMenu::None;
        ws.shell.active_nav = Settings;
    })
    .unwrap();
    send_spec(win, &mut vcx, os, "secondary-l");
    assert!(
        win.read_with(&vcx, |ws, _| !ws.workspace.composer.focused)
            .unwrap()
    );

    // composer.voice chord toggles voice (fixture emits neutral toast) without flipping sidebar,
    // and is blocked on Settings, open menus, and key repeat.
    let voice_spec = if cfg!(target_os = "macos") {
        "ctrl-b"
    } else {
        "ctrl-alt-v"
    };
    win.update(&mut vcx, |ws, _, _| ws.shell.toasts.clear())
        .unwrap();
    send_spec(win, &mut vcx, os, voice_spec);
    assert!(
        win.read_with(&vcx, |ws, _| ws.shell.toasts.is_empty())
            .unwrap()
    );
    win.update(&mut vcx, |ws, w, cx| {
        ws.shell.active_nav = Chats;
        ws.shell.sidebar_open = true;
        ws.workspace.composer.open_menu = ComposerMenu::More;
        w.focus(&ws.focus.clone(), cx);
        ws.handle_key_down(&held_event(os, voice_spec, false), w, cx);
        ws.workspace.composer.open_menu = ComposerMenu::None;
        ws.handle_key_down(&held_event(os, voice_spec, true), w, cx);
    })
    .unwrap();
    assert!(
        win.read_with(&vcx, |ws, _| ws.shell.toasts.is_empty())
            .unwrap()
    );
    send_spec(win, &mut vcx, os, voice_spec);
    assert!(
        win.read_with(&vcx, |ws, _| {
            ws.shell.sidebar_open
                && ws
                    .shell
                    .toasts
                    .last()
                    .is_some_and(|t| t.title == "Voice input")
        })
        .unwrap()
    );
    // mod+shift+f stays on Settings; non-primary `b` does not flip sidebar; mod+l respects connect input.
    let other_b = if cfg!(target_os = "macos") {
        "ctrl-b"
    } else {
        "cmd-b"
    };
    send_spec(win, &mut vcx, os, other_b);
    assert!(win.read_with(&vcx, |ws, _| ws.shell.sidebar_open).unwrap());
    win.update(&mut vcx, |ws, _, _| {
        (ws.shell.active_nav, ws.shell.sidebar_open) = (Settings, false);
    })
    .unwrap();
    send_spec(win, &mut vcx, os, "secondary-shift-f");
    assert!(
        win.read_with(&vcx, |ws, _| !ws.shell.sidebar_open
            && !ws.workspace.sidebar.search_focused)
            .unwrap()
    );
    win.update(&mut vcx, |ws, w, cx| {
        ws.shell.active_nav = Chats;
        ws.workspace.composer.focused = false;
        w.focus(&ws.gateway_input.read(cx).focus_handle(cx), cx);
    })
    .unwrap();
    vcx.run_until_parked();
    send_spec(win, &mut vcx, os, "secondary-l");
    assert!(
        win.update(&mut vcx, |ws, w, cx| {
            ws.gateway_input.read(cx).focus_handle(cx).is_focused(w)
                && !ws.composer_input.read(cx).focus_handle(cx).is_focused(w)
        })
        .unwrap()
    );
}

#[gpui::test]
fn escape_cancels_running_turn_only_when_unfocused_and_unblocked(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let os = cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        cx.platform_info().os
    });
    let (win, mut vcx) = open_fixture(cx);
    let busy = |vcx: &VisualTestContext| {
        win.read_with(vcx, |ws, _| {
            ws.workspace.composer.busy || ws.workspace.transcript.busy
        })
        .unwrap()
    };

    // Overlay, modal, and non-native nav take priority over canceling a busy turn.
    win.update(&mut vcx, |ws, w, cx| {
        (ws.workspace.composer.busy, ws.workspace.transcript.busy) = (true, true);
        ws.shell.tab_menu_open = true;
        ws.shell.active_nav = Settings;
        ws.rename = Some(RenameSessionState::new("s-1".into(), "A".into()));
        w.focus(&ws.focus.clone(), cx);
    })
    .unwrap();
    send_spec(win, &mut vcx, os, "escape");
    assert!(busy(&vcx) && win.read_with(&vcx, |ws, _| ws.rename.is_none()).unwrap());
    send_spec(win, &mut vcx, os, "escape");
    assert!(
        busy(&vcx)
            && win
                .read_with(&vcx, |ws, _| !ws.shell.tab_menu_open)
                .unwrap()
    );
    send_spec(win, &mut vcx, os, "escape");
    assert!(
        busy(&vcx)
            && win
                .read_with(&vcx, |ws, _| ws.shell.active_nav == Chats)
                .unwrap()
    );

    // Modified, held, and non-composer-input-focused Escape do not cancel; focused-composer
    // Escape matches Desktop `composer/index.tsx:429-464,1439-1443` (dismisses open menus
    // first, then halts the running turn when nothing remains to dismiss).
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_key_down(&held_event(os, "escape", true), w, cx);
        ws.handle_key_down(&held_event(os, "cmd-escape", false), w, cx);
        ws.handle_key_down(&held_event(os, "ctrl-escape", false), w, cx);
        let token = ws.token_input.focus_handle(cx);
        w.focus(&token, cx);
    })
    .unwrap();
    send_spec(win, &mut vcx, os, "escape");
    assert!(busy(&vcx));

    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace.composer.open_menu = wings_composer::model::ComposerMenu::Model;
        ws.focus_composer(w, cx);
    })
    .unwrap();
    send_spec(win, &mut vcx, os, "escape");
    assert!(busy(&vcx), "first Escape must dismiss open composer menu");
    send_spec(win, &mut vcx, os, "escape");
    assert!(!busy(&vcx), "second Escape in focused composer halts turn");
    win.update(&mut vcx, |ws, _, _| {
        (ws.workspace.composer.busy, ws.workspace.transcript.busy) = (true, true);
    })
    .unwrap();

    // Voice-active and transcribing block cancel (tested via direct handle_key_down before
    // Fixture render's `cancel_if_disconnected` resets voice flags).
    for transcribing in [false, true] {
        win.update(&mut vcx, |ws, w, cx| {
            ws.workspace.composer.focused = false;
            ws.workspace.composer.voice_active = !transcribing;
            ws.workspace.composer.transcribing = transcribing;
            w.focus(&ws.focus.clone(), cx);
            ws.handle_key_down(&held_event(os, "escape", false), w, cx);
        })
        .unwrap();
        assert!(busy(&vcx), "transcribing={transcribing} must not cancel");
    }

    for is_clarify in [false, true] {
        win.update(&mut vcx, |ws, w, cx| {
            (
                ws.workspace.composer.voice_active,
                ws.workspace.composer.transcribing,
            ) = (false, false);
            ws.workspace.composer.focused = false;
            let mut msg = TranscriptMessage {
                id: "m1".into(),
                role: MessageRole::Assistant,
                ..Default::default()
            };
            msg.approval = (!is_clarify).then(ApprovalCardModel::default);
            msg.clarify = is_clarify.then(ClarifyCardModel::default);
            ws.workspace.transcript.messages = vec![msg].into();
            w.focus(&ws.focus.clone(), cx);
        })
        .unwrap();
        send_spec(win, &mut vcx, os, "escape");
        assert!(busy(&vcx), "is_clarify={is_clarify} must not cancel");
    }

    // Clear and unfocused on Chats: plain Escape cancels the running turn.
    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace.composer.voice_active = false;
        ws.workspace.transcript.messages.clear();
        w.focus(&ws.focus.clone(), cx);
    })
    .unwrap();
    send_spec(win, &mut vcx, os, "escape");
    assert!(!busy(&vcx));

    // Live mode: plain Escape dispatches `session.interrupt` via `Client::stop`.
    let (wire_tx, mut wire_rx) = unbounded_channel();
    cx.update(|cx| {
        let mut client = Client::new(wire_tx);
        client.phase = Phase::Online;
        client.tabs[0].chat.id = "sess-live".into();
        client.tabs[0].chat.busy = true;
        cx.set_global(ProtocolClientGlobal(client));
    });
    let live_win = cx.add_window(|_, cx| {
        let mut ws = LoadedWorkspace::empty(Some("http://127.0.0.1:8642".into()));
        ws.create_new_chat(None);
        WingsWorkspace::from_loaded(ws, ConnectionMode::Connected, RuntimeOptions::default(), cx)
    });
    let mut lvcx = VisualTestContext::from_window(live_win.into(), cx);
    live_win
        .update(&mut lvcx, |ws, w, cx| {
            w.activate_window();
            w.focus(&ws.focus.clone(), cx);
            ws.workspace.composer.focused = false;
            (ws.workspace.composer.busy, ws.workspace.transcript.busy) = (true, true);
            ws.workspace.transcript.messages.push(TranscriptMessage {
                id: "u1".into(),
                role: MessageRole::User,
                content: "hi".into(),
                ..Default::default()
            });
        })
        .unwrap();
    lvcx.run_until_parked();
    send_spec(live_win, &mut lvcx, os, "escape");
    let cmds: Vec<_> = std::iter::from_fn(|| wire_rx.try_recv().ok()).collect();
    assert!(
        cmds.iter()
            .any(|c| matches!(c, Command::Rpc { method, .. } if method == "session.interrupt"))
    );
}

#[gpui::test]
fn bare_pageup_and_pagedown_scroll_from_root_and_composer_with_guards(
    cx: &mut gpui::TestAppContext,
) {
    install_test_guards();
    let os = cx.update(|cx| {
        let opts = RuntimeOptions::default();
        register_globals(cx, opts, None);
        cx.platform_info().os
    });
    let mut loaded = LoadedWorkspace::empty(None);
    let sid = loaded.create_new_chat(None);
    for idx in 0..36 {
        loaded.transcript.messages.push(TranscriptMessage {
            id: format!("k-{idx}"),
            role: [MessageRole::User, MessageRole::Assistant][idx % 2],
            content: format!("Turn {idx}: repeated paragraph text for paging.\n\nLine two."),
            ..Default::default()
        });
    }
    if let Some(rec) = loaded.sessions.get_mut(&sid) {
        rec.messages.clone_from(&loaded.transcript.messages);
    }
    loaded.active_session_id = Some(sid);
    let win = cx.open_window(gpui::size(gpui::px(1200.0), gpui::px(600.0)), |_, cx| {
        WingsWorkspace::from_loaded(loaded, ConnectionMode::Connected, Default::default(), cx)
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let draw = |v: &mut VisualTestContext| {
        v.update(|w, app| {
            w.refresh();
            w.draw(app).clear(app);
        });
        v.run_until_parked();
    };
    win.update(&mut vcx, |ws, w, cx| {
        w.activate_window();
        let mut first = wings_shell::model::TabItem::new("tab-0", "Chat 1");
        first.active = true;
        ws.shell.tabs = vec![first, wings_shell::model::TabItem::new("tab-1", "Chat 2")];
        w.focus(&ws.focus.clone(), cx);
    })
    .unwrap();
    draw(&mut vcx);
    let (max_y, vp_h, tab0) = win
        .read_with(&vcx, |ws, _| {
            (
                ws.transcript_scroll.max_offset().y,
                ws.transcript_scroll.bounds().size.height,
                ws.shell.active_tab().unwrap().id.clone(),
            )
        })
        .unwrap();
    let offset_y = |v: &VisualTestContext| {
        win.read_with(v, |ws, _| ws.transcript_scroll.offset().y)
            .unwrap()
    };
    let active = |v: &VisualTestContext| {
        win.read_with(v, |ws, _| ws.shell.active_tab().unwrap().id.clone())
            .unwrap()
    };
    assert!(max_y > vp_h && offset_y(&vcx) == -max_y);

    // Root focus, focused ComposerInput (must bubble), and held repeat all page without switching tab.
    for focus_composer in [false, true] {
        win.update(&mut vcx, |ws, w, cx| {
            if focus_composer {
                w.focus(&ws.composer_input.read(cx).focus_handle(cx), cx);
            } else {
                w.focus(&ws.focus.clone(), cx);
            }
        })
        .unwrap();
        vcx.run_until_parked();
        send_spec(win, &mut vcx, os, "pageup");
        assert_eq!(offset_y(&vcx), -max_y + vp_h);
        assert_eq!(active(&vcx), tab0);
        send_spec(win, &mut vcx, os, "pagedown");
        assert_eq!(offset_y(&vcx), -max_y);
        assert_eq!(active(&vcx), tab0);
    }
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_key_down(&held_event(os, "pageup", true), w, cx);
    })
    .unwrap();
    let mid = offset_y(&vcx);
    assert_eq!(mid, -max_y + vp_h);

    // Modified chords, overlays, menus, non-Chats nav, sidebar search, and connect inputs block paging.
    for spec in ["shift-pageup", "alt-pageup", "cmd-pageup", "shift-pagedown"] {
        send_spec(win, &mut vcx, os, spec);
        assert_eq!(offset_y(&vcx), mid, "{spec} should not scroll");
    }
    let blocked: [fn(&mut WingsWorkspace); 7] = [
        |ws| ws.shell.active_nav = Settings,
        |ws| ws.shell.notifications_open = true,
        |ws| ws.shell.command_palette_open = true,
        |ws| ws.workspace.composer.open_menu = ComposerMenu::Model,
        |ws| ws.workspace.composer.open_menu = ComposerMenu::Effort,
        |ws| (ws.shell.sidebar_open, ws.workspace.sidebar.search_focused) = (true, true),
        |ws| (ws.shell.sidebar_open, ws.workspace.sidebar.search_focused) = (false, true),
    ];
    for mutate in blocked {
        win.update(&mut vcx, |ws, w, cx| {
            ws.shell.active_nav = Chats;
            ws.shell.notifications_open = false;
            ws.shell.command_palette_open = false;
            ws.workspace.composer.open_menu = ComposerMenu::None;
            ws.workspace.sidebar.search_focused = false;
            mutate(ws);
            w.focus(&ws.focus.clone(), cx);
            ws.handle_key_down(&held_event(os, "pageup", false), w, cx);
            assert_eq!(ws.transcript_scroll.offset().y, mid);
            ws.handle_key_down(&held_event(os, "pagedown", false), w, cx);
            assert_eq!(ws.transcript_scroll.offset().y, mid);
        })
        .unwrap();
        assert_eq!(offset_y(&vcx), mid);
    }
    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace.sidebar.search_focused = false;
        ws.shell.sidebar_open = true;
        w.focus(&ws.gateway_input.read(cx).focus_handle(cx), cx);
        ws.handle_key_down(&held_event(os, "pageup", false), w, cx);
        w.focus(&ws.token_input.read(cx).focus_handle(cx), cx);
        ws.handle_key_down(&held_event(os, "pageup", false), w, cx);
        ws.rename = Some(RenameSessionState::new("s-1".into(), "A".into()));
        w.focus(&ws.focus.clone(), cx);
        ws.handle_key_down(&held_event(os, "pageup", false), w, cx);
        ws.rename = None;
        ws.delete = Some(DeleteSessionState::new("s-1".into(), "A".into()));
        ws.handle_key_down(&held_event(os, "pageup", false), w, cx);
        ws.delete = None;
        assert_eq!(ws.transcript_scroll.offset().y, mid);
        ws.workspace.transcript.messages.clear();
        ws.handle_key_down(&held_event(os, "pageup", false), w, cx);
        assert_eq!(ws.transcript_scroll.offset().y, mid);
    })
    .unwrap();
}
