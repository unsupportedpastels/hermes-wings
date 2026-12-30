//! Typing-isolation and preset-save safety tests for the layout editor.
use super::grid::init_columns;
use super::presets::{self, LayoutPreset, MAX_PRESETS};
use super::tests::open_live;
use super::*;
use gpui::{
    Focusable, KeyDownEvent, KeyUpEvent, Keystroke, PlatformInput, TestAppContext,
    VisualTestContext,
};
use serde_json::json;
use wings_protocol::api::{Command, Connection};
use wings_protocol::core::{Client, Phase, Tab};

#[gpui::test]
fn floating_card_allows_chat_typing_and_zone_editor_blocks_it(cx: &mut TestAppContext) {
    let (win, dir) = open_live(cx, "typing");
    let mut v = VisualTestContext::from_window(win.into(), cx);
    // Focus composer and start with known text.
    win.update(&mut v, |ws, w, cx| {
        ws.composer_input.update(cx, |i, cx| i.set_text("keep", cx));
        ws.workspace.composer.text = "keep".into();
        ws.focus_composer(w, cx);
        open(ws, w, cx);
    })
    .unwrap();
    v.update(|w, app| {
        w.refresh();
        w.draw(app).clear(app);
    });
    v.run_until_parked();

    // Floating card alone is modeless (matching pin edit-bar.tsx): user can keep typing in chat.
    let (is_blocking, focused) = win
        .update(&mut v, |ws, w, cx| {
            (
                crate::menu_gate::any_blocking_surface(ws, w, cx),
                ws.composer_input.focus_handle(cx).is_focused(w),
            )
        })
        .unwrap();
    assert!(
        !is_blocking,
        "floating Layouts card alone must not block chat typing"
    );
    assert!(
        focused,
        "composer must stay focused when only the floating card is open"
    );
    v.simulate_input(" ok");
    v.run_until_parked();
    assert_eq!(
        win.read_with(&v, |ws, cx| ws.composer_input.read(cx).text().to_owned())
            .unwrap(),
        "keep ok"
    );

    // Open Zone editor: focus must leave composer immediately and keys/Enter must not leak.
    win.update(&mut v, open_zone_editor).unwrap();
    // Same-frame check before refresh!
    v.simulate_input("xyz");
    v.simulate_keystrokes("enter");
    v.run_until_parked();
    v.update(|w, cx| {
        w.refresh();
        w.draw(cx).clear(cx);
    });
    let (text_after, zone_blocking) = win
        .update(&mut v, |ws, w, cx| {
            (
                ws.composer_input.read(cx).text().to_owned(),
                crate::menu_gate::any_blocking_surface(ws, w, cx),
            )
        })
        .unwrap();
    assert!(zone_blocking, "Zone editor must block message box typing");
    assert_eq!(
        text_after, "keep ok",
        "Zone editor leaked input or Enter into composer"
    );

    // Next-frame check after refresh.
    v.simulate_keystrokes("a b enter");
    v.run_until_parked();
    assert_eq!(
        win.read_with(&v, |ws, cx| ws.composer_input.read(cx).text().to_owned())
            .unwrap(),
        "keep ok"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn preset_save_errors_limit_and_unreadable_file_are_safe(cx: &mut TestAppContext) {
    let (win, dir) = open_live(cx, "save-safe");
    let mut v = VisualTestContext::from_window(win.into(), cx);

    // 1. Unwritable path (a directory sits where the JSON file belongs).
    let bad_dir = dir.join("is-a-dir");
    std::fs::create_dir_all(&bad_dir).unwrap();
    win.update(&mut v, |ws, w, cx| {
        ws.shell.toasts.clear();
        open(ws, w, cx);
        set_path_for_test(ws, Some(bad_dir.clone()), cx);
        begin_save_current(ws, w, cx);
        let inp = ws
            .live
            .layout_editor
            .as_ref()
            .unwrap()
            .saving
            .as_ref()
            .unwrap()
            .input
            .clone();
        inp.update(cx, |i, cx| i.set_text("SessionOnly", cx));
        commit_save_current(ws, w, cx);
        let st = ws.live.layout_editor.as_ref().unwrap();
        assert_eq!(
            st.custom.len(),
            1,
            "failed save must keep template for this run"
        );
        assert_eq!(st.custom[0].name, "SessionOnly");
        assert!(
            !ws.shell.toasts.is_empty(),
            "failed save must show a plain notice"
        );
        close(ws, w, cx);
    })
    .unwrap();

    // 2. Limit of 32: saving the 33rd notifies instead of silently dropping.
    let ok_path = dir.join("limit.json");
    win.update(&mut v, |ws, w, cx| {
        ws.shell.toasts.clear();
        open(ws, w, cx);
        set_path_for_test(ws, Some(ok_path.clone()), cx);
        let st = ws.live.layout_editor.as_mut().unwrap();
        for i in 0..MAX_PRESETS {
            st.custom.push(LayoutPreset {
                id: format!("user-p-{i}"),
                name: format!("P{i}"),
                sidebar_open: true,
                right_open: false,
                flipped: false,
                grid: None,
            });
        }
        assert!(presets::save_to(&ok_path, &st.custom).is_ok());
        begin_save_current(ws, w, cx);
        let inp = ws
            .live
            .layout_editor
            .as_ref()
            .unwrap()
            .saving
            .as_ref()
            .unwrap()
            .input
            .clone();
        inp.update(cx, |i, cx| i.set_text("ThirtyThird", cx));
        commit_save_current(ws, w, cx);
        let st = ws.live.layout_editor.as_ref().unwrap();
        assert_eq!(st.custom.len(), MAX_PRESETS, "33rd must not be added");
        assert!(
            ws.shell.toasts.iter().any(|t| t.title.contains("32")),
            "must tell user about the 32-layout limit: {:?}",
            ws.shell.toasts.iter().map(|t| &t.title).collect::<Vec<_>>()
        );
        // Also via zone editor save.
        ws.shell.toasts.clear();
        open_zone_editor(ws, w, cx);
        {
            let z = ws
                .live
                .layout_editor
                .as_mut()
                .unwrap()
                .zone
                .as_mut()
                .unwrap();
            z.model = init_columns(2);
            let zin = z.name_input.clone();
            zin.update(cx, |i, cx| i.set_text("ThirtyThirdZone", cx));
        }
        save_and_apply_zone(ws, w, cx);
        assert_eq!(
            ws.live.layout_editor.as_ref().unwrap().custom.len(),
            MAX_PRESETS
        );
        assert!(ws.shell.toasts.iter().any(|t| t.title.contains("32")));
        close(ws, w, cx);
    })
    .unwrap();

    // 3. Newer-version and damaged files must NEVER be overwritten on save.
    for (label, raw) in [
        (
            "newer.json",
            br#"{"version": 99, "presets": [{"id": "user-future"}]}"#.as_slice(),
        ),
        ("damaged.json", b"{not valid json".as_slice()),
    ] {
        let p = dir.join(label);
        std::fs::write(&p, raw).unwrap();
        win.update(&mut v, |ws, w, cx| {
            ws.shell.toasts.clear();
            open(ws, w, cx);
            set_path_for_test(ws, Some(p.clone()), cx);
            begin_save_current(ws, w, cx);
            let inp = ws
                .live
                .layout_editor
                .as_ref()
                .unwrap()
                .saving
                .as_ref()
                .unwrap()
                .input
                .clone();
            inp.update(cx, |i, cx| i.set_text("TempOne", cx));
            commit_save_current(ws, w, cx);
            assert_eq!(ws.live.layout_editor.as_ref().unwrap().custom.len(), 1);
            assert!(
                !ws.shell.toasts.is_empty(),
                "{label}: expected warning toast"
            );
            let id = ws.live.layout_editor.as_ref().unwrap().custom[0].id.clone();
            delete_preset(ws, &id, cx);
            close(ws, w, cx);
        })
        .unwrap();
        assert_eq!(
            std::fs::read(&p).unwrap(),
            raw,
            "{label} was overwritten instead of preserved!"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn unsaved_preset_and_failed_delete_survive_close_and_reopen(cx: &mut TestAppContext) {
    let (win, dir) = open_live(cx, "session-reopen");
    let mut v = VisualTestContext::from_window(win.into(), cx);

    // 1. Failed save on an unwritable path (directory) survives close + reopen.
    let bad_dir = dir.join("is-a-dir");
    std::fs::create_dir_all(&bad_dir).unwrap();
    let other_path = dir.join("other.json");
    win.update(&mut v, |ws, w, cx| {
        open(ws, w, cx);
        set_path_for_test(ws, Some(bad_dir.clone()), cx);
        begin_save_current(ws, w, cx);
        let inp = ws
            .live
            .layout_editor
            .as_ref()
            .unwrap()
            .saving
            .as_ref()
            .unwrap()
            .input
            .clone();
        inp.update(cx, |i, cx| i.set_text("KeepAfterReopen", cx));
        commit_save_current(ws, w, cx);
        assert_eq!(ws.live.layout_editor.as_ref().unwrap().custom.len(), 1);
        close(ws, w, cx);

        open(ws, w, cx);
        set_path_for_test(ws, Some(bad_dir.clone()), cx);
        let names: Vec<String> = ws
            .live
            .layout_editor
            .as_ref()
            .unwrap()
            .custom
            .iter()
            .map(|p| p.name.clone())
            .collect();
        assert_eq!(
            names,
            vec!["KeepAfterReopen"],
            "unsaved template vanished after closing and reopening the Layouts card"
        );
        // Unrelated path stays clean.
        set_path_for_test(ws, Some(other_path.clone()), cx);
        assert!(ws.live.layout_editor.as_ref().unwrap().custom.is_empty());
        close(ws, w, cx);
    })
    .unwrap();

    // 2. Newer-version file: failed save survives reopen, file stays untouched, failed delete persists.
    let newer = dir.join("newer.json");
    let raw = br#"{"version": 99, "presets": [{"id": "user-future"}]}"#;
    std::fs::write(&newer, raw).unwrap();
    win.update(&mut v, |ws, w, cx| {
        open(ws, w, cx);
        set_path_for_test(ws, Some(newer.clone()), cx);
        open_zone_editor(ws, w, cx);
        {
            let z = ws
                .live
                .layout_editor
                .as_mut()
                .unwrap()
                .zone
                .as_mut()
                .unwrap();
            z.model = init_columns(2);
            let zin = z.name_input.clone();
            zin.update(cx, |i, cx| i.set_text("ZoneTemp", cx));
        }
        save_and_apply_zone(ws, w, cx);
        close(ws, w, cx);

        open(ws, w, cx);
        set_path_for_test(ws, Some(newer.clone()), cx);
        let st = ws.live.layout_editor.as_ref().unwrap();
        assert_eq!(st.custom.len(), 1);
        assert_eq!(st.custom[0].name, "ZoneTemp");
        let id = st.custom[0].id.clone();
        delete_preset(ws, &id, cx);
        close(ws, w, cx);

        open(ws, w, cx);
        set_path_for_test(ws, Some(newer.clone()), cx);
        assert!(ws.live.layout_editor.as_ref().unwrap().custom.is_empty());
        close(ws, w, cx);
    })
    .unwrap();
    assert_eq!(std::fs::read(&newer).unwrap(), raw);

    // 3. Failed delete of an existing saved preset survives reopen even while disk still holds it,
    //    and a later successful save clears the session override and writes the updated list.
    let del_dir = dir.join("del-case");
    std::fs::create_dir_all(&del_dir).unwrap();
    let del_path = del_dir.join("presets.json");
    let initial = vec![
        LayoutPreset {
            id: "user-alpha".into(),
            name: "Alpha".into(),
            sidebar_open: true,
            right_open: false,
            flipped: false,
            grid: None,
        },
        LayoutPreset {
            id: "user-beta".into(),
            name: "Beta".into(),
            sidebar_open: false,
            right_open: true,
            flipped: false,
            grid: None,
        },
    ];
    presets::save_to(&del_path, &initial).unwrap();
    win.update(&mut v, |ws, w, cx| {
        ws.shell.toasts.clear();
        open(ws, w, cx);
        set_path_for_test(ws, Some(del_path.clone()), cx);
        // Block persistence by replacing the file with a directory, then delete Alpha.
        std::fs::remove_file(&del_path).unwrap();
        std::fs::create_dir(&del_path).unwrap();
        delete_preset(ws, "user-alpha", cx);
        assert!(
            ws.shell
                .toasts
                .iter()
                .any(|t| t.title.contains("until you quit")),
            "failed delete must show until-you-quit warning"
        );
        close(ws, w, cx);

        // Restore the old file on disk; reopening in this run must keep Alpha deleted.
        std::fs::remove_dir(&del_path).unwrap();
        presets::save_to(&del_path, &initial).unwrap();
        open(ws, w, cx);
        set_path_for_test(ws, Some(del_path.clone()), cx);
        let ids: Vec<String> = ws
            .live
            .layout_editor
            .as_ref()
            .unwrap()
            .custom
            .iter()
            .map(|p| p.id.clone())
            .collect();
        assert_eq!(ids, vec!["user-beta"], "failed delete came back on reopen");

        // Saving Gamma now succeeds and persists [Beta, Gamma] to disk.
        begin_save_current(ws, w, cx);
        let inp = ws
            .live
            .layout_editor
            .as_ref()
            .unwrap()
            .saving
            .as_ref()
            .unwrap()
            .input
            .clone();
        inp.update(cx, |i, cx| i.set_text("Gamma", cx));
        commit_save_current(ws, w, cx);
        close(ws, w, cx);
    })
    .unwrap();
    let on_disk: Vec<String> = presets::load_from(&del_path)
        .into_iter()
        .map(|p| p.name)
        .collect();
    assert_eq!(on_disk, vec!["Beta", "Gamma"]);

    // Verify the successful save cleared the session override (external edit now loads).
    let delta = vec![LayoutPreset {
        id: "user-delta".into(),
        name: "Delta".into(),
        sidebar_open: true,
        right_open: false,
        flipped: false,
        grid: None,
    }];
    presets::save_to(&del_path, &delta).unwrap();
    win.update(&mut v, |ws, w, cx| {
        open(ws, w, cx);
        set_path_for_test(ws, Some(del_path.clone()), cx);
        let ids: Vec<String> = ws
            .live
            .layout_editor
            .as_ref()
            .unwrap()
            .custom
            .iter()
            .map(|p| p.id.clone())
            .collect();
        assert_eq!(
            ids,
            vec!["user-delta"],
            "stale session cache was not cleared"
        );
        close(ws, w, cx);
    })
    .unwrap();

    // 4. On Unix, an unreadable-for-writing parent directory triggers SaveError::Io while the
    //    file itself stays readable; failed save and delete both survive close + reopen.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let ro_dir = dir.join("ro-parent");
        std::fs::create_dir_all(&ro_dir).unwrap();
        let ro_path = ro_dir.join("presets.json");
        presets::save_to(&ro_path, &initial).unwrap();
        std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        win.update(&mut v, |ws, w, cx| {
            open(ws, w, cx);
            set_path_for_test(ws, Some(ro_path.clone()), cx);
            delete_preset(ws, "user-alpha", cx);
            close(ws, w, cx);

            open(ws, w, cx);
            set_path_for_test(ws, Some(ro_path.clone()), cx);
            let ids: Vec<String> = ws
                .live
                .layout_editor
                .as_ref()
                .unwrap()
                .custom
                .iter()
                .map(|p| p.id.clone())
                .collect();
            assert_eq!(
                ids,
                vec!["user-beta"],
                "Io failed delete came back on reopen"
            );
            begin_save_current(ws, w, cx);
            let inp = ws
                .live
                .layout_editor
                .as_ref()
                .unwrap()
                .saving
                .as_ref()
                .unwrap()
                .input
                .clone();
            inp.update(cx, |i, cx| i.set_text("Epsilon", cx));
            commit_save_current(ws, w, cx);
            close(ws, w, cx);

            open(ws, w, cx);
            set_path_for_test(ws, Some(ro_path.clone()), cx);
            let names: Vec<String> = ws
                .live
                .layout_editor
                .as_ref()
                .unwrap()
                .custom
                .iter()
                .map(|p| p.name.clone())
                .collect();
            assert_eq!(
                names,
                vec!["Beta", "Epsilon"],
                "Io failed save vanished on reopen"
            );
            close(ws, w, cx);
        })
        .unwrap();
        std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    let _ = std::fs::remove_dir_all(&dir);
}

fn send_key(v: &mut VisualTestContext, key: &'static str, is_held: bool) {
    v.update(|w, cx| {
        let os = cx.platform_info().os;
        let keystroke = Keystroke::parse_with_os(key, os).unwrap();
        w.dispatch_event(
            PlatformInput::KeyDown(KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held,
                prefer_character_input: false,
            }),
            cx,
        );
        if !is_held {
            w.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke }), cx);
        }
    });
    v.run_until_parked();
}

fn approval_responses(wire: &mut tokio::sync::mpsc::UnboundedReceiver<Command>) -> Vec<String> {
    std::iter::from_fn(|| wire.try_recv().ok())
        .filter_map(|cmd| match cmd {
            Command::Rpc { method, .. }
                if matches!(method.as_str(), "approval.respond" | "clarify.respond") =>
            {
                Some(method)
            }
            _ => None,
        })
        .collect()
}

fn draw_win(v: &mut VisualTestContext) {
    v.refresh().unwrap();
    v.run_until_parked();
}

fn ask_prompt(
    win: gpui::WindowHandle<Ws>,
    v: &mut VisualTestContext,
    is_approval: bool,
    payload: serde_json::Value,
) {
    win.update(v, |ws, w, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.phase = Phase::Online;
            let tab = &mut g.0.tabs[0];
            tab.draft.clear();
            tab.chat.busy = true;
            tab.chat.questions.clear();
            tab.chat
                .ask(json!("p0"), Some(tab.chat.generation), is_approval, payload);
        });
        ws.composer_input.update(cx, |i, cx| i.set_text("", cx));
        ws.workspace.composer.text.clear();
        ws.workspace.transcript.approval_ui.denying = None;
        ws.workspace.transcript.approval_ui.sent = None;
        ws.workspace.transcript.approval_ui.confirm = None;
        ws.clarify_slot.cursor = None;
        ws.clarify_slot.target = None;
        ws.workspace.transcript.clarify_selections.clear();
        ws.project_client_now(cx);
        ws.sync_from_client(w, cx);
        cx.notify();
    })
    .unwrap();
    draw_win(v);
    assert!(
        win.read_with(v, |ws, _| {
            ws.workspace.composer.text.is_empty()
                && ws.workspace.transcript.messages.iter().any(|m| {
                    if is_approval {
                        m.approval.as_ref().is_some_and(|a| !a.waiting)
                    } else {
                        m.clarify.is_some()
                    }
                })
        })
        .unwrap(),
        "prompt not rendered into transcript (is_approval={is_approval})"
    );
}

#[gpui::test]
fn layout_card_shields_approvals_clarify_and_yields_escape_to_higher_dialogs(
    cx: &mut TestAppContext,
) {
    let (win, dir) = open_live(cx, "card-shields");
    let (tx, mut wire) = tokio::sync::mpsc::unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "http://127.0.0.1:9".into(),
        profile: "default".into(),
        ..Default::default()
    });
    client.phase = Phase::Online;
    let mut tab = Tab::new(77);
    (tab.chat.id, tab.chat.stored) = ("s1".into(), "s1".into());
    tab.chat.push("user", "go".into());
    (client.tabs, client.selected) = (vec![tab], 0);
    let mut v = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut v, |ws, w, cx| {
        cx.set_global(Pcg(client));
        ws.live.last_projection_key = None;
        ws.live.approval_decisions.clear();
        ws.project_client_now(cx);
        ws.sync_from_client(w, cx);
        w.activate_window();
    })
    .unwrap();
    draw_win(&mut v);
    let preset_path = dir.join(presets::FILE_NAME);
    let cmd_payload = || json!({"command": "ls", "choices": ["once", "session", "always", "deny"]});

    // Baseline without the Layouts card: Enter on root focus approves the command.
    ask_prompt(win, &mut v, true, cmd_payload());
    let _ = approval_responses(&mut wire);
    win.update(&mut v, |ws, w, cx| w.focus(&ws.focus, cx))
        .unwrap();
    draw_win(&mut v);
    send_key(&mut v, "enter", false);
    assert_eq!(approval_responses(&mut wire), vec!["approval.respond"]);

    // With Layouts card open (floating over chat, still allowing composer typing):
    // Enter / Cmd+Enter / Ctrl+Enter / Cmd+Escape on root focus, empty composer,
    // after applying a preset, or inside the save-name field must never answer.
    ask_prompt(win, &mut v, true, cmd_payload());
    win.update(&mut v, |ws, w, cx| {
        open(ws, w, cx);
        set_path_for_test(ws, Some(preset_path.clone()), cx);
        w.focus(&ws.focus, cx);
    })
    .unwrap();
    draw_win(&mut v);
    let _ = approval_responses(&mut wire);

    for key in ["enter", "cmd-enter", "ctrl-enter", "cmd-escape"] {
        send_key(&mut v, key, false);
        assert!(approval_responses(&mut wire).is_empty(), "root {key}");
    }
    // Empty composer focused.
    win.update(&mut v, |ws, w, cx| ws.focus_composer(w, cx))
        .unwrap();
    for key in ["enter", "cmd-enter", "ctrl-enter", "cmd-escape"] {
        send_key(&mut v, key, false);
        assert!(approval_responses(&mut wire).is_empty(), "composer {key}");
    }
    // After applying a preset (card button path).
    let def = presets::builtin(false).remove(0);
    win.update(&mut v, |ws, w, cx| {
        apply_preset(ws, &def, w, cx);
        w.focus(&ws.focus, cx);
    })
    .unwrap();
    send_key(&mut v, "enter", false);
    assert!(approval_responses(&mut wire).is_empty(), "after preset");

    // Save-name input: Enter commits the layout; modified keys & Escape never approve.
    win.update(&mut v, begin_save_current).unwrap();
    win.update(&mut v, |ws, _, cx| {
        let inp = ws
            .live
            .layout_editor
            .as_ref()
            .unwrap()
            .saving
            .as_ref()
            .unwrap()
            .input
            .clone();
        inp.update(cx, |i, cx| i.set_text("SafePreset", cx));
    })
    .unwrap();
    draw_win(&mut v);
    for key in ["cmd-enter", "ctrl-enter", "cmd-escape"] {
        send_key(&mut v, key, false);
        assert!(approval_responses(&mut wire).is_empty(), "save field {key}");
    }
    send_key(&mut v, "enter", false);
    assert!(approval_responses(&mut wire).is_empty(), "save enter");
    assert_eq!(presets::load_from(&preset_path).len(), 1);
    // Focus returned to ws.focus; Enter still does not approve while card stays open.
    send_key(&mut v, "enter", false);
    assert!(approval_responses(&mut wire).is_empty(), "post-save enter");

    // Escape in save-name input cancels only the input (card stays open, approval intact).
    win.update(&mut v, begin_save_current).unwrap();
    send_key(&mut v, "escape", false);
    assert!(approval_responses(&mut wire).is_empty());
    assert!(
        win.read_with(&v, |ws, _| is_open(ws)
            && ws.live.layout_editor.as_ref().unwrap().saving.is_none())
            .unwrap()
    );

    // Higher dialog (command palette) above the Layouts card gets Escape first.
    win.update(&mut v, |ws, _, cx| {
        ws.shell.command_palette_open = true;
        cx.notify();
    })
    .unwrap();
    draw_win(&mut v);
    send_key(&mut v, "escape", false);
    assert!(
        win.read_with(&v, |ws, _| !ws.shell.command_palette_open && is_open(ws))
            .unwrap()
    );
    // Higher modal (open_failed) above the Layouts card also gets Escape first.
    win.update(&mut v, |ws, _, cx| {
        crate::open_failed::show(ws, "https://test.invalid", false, cx);
    })
    .unwrap();
    draw_win(&mut v);
    send_key(&mut v, "escape", false);
    assert!(
        win.read_with(&v, |ws, _| ws.open_failed.is_none() && is_open(ws))
            .unwrap()
    );
    // Held Escape does not blow through to close the card behind it.
    send_key(&mut v, "escape", true);
    assert!(win.read_with(&v, |ws, _| is_open(ws)).unwrap());

    // Plain Escape closes the Layouts card only; approval remains intact until next Escape.
    send_key(&mut v, "escape", false);
    assert!(win.read_with(&v, |ws, _| !is_open(ws)).unwrap());
    assert!(approval_responses(&mut wire).is_empty());
    send_key(&mut v, "escape", false);
    assert_eq!(approval_responses(&mut wire), vec!["approval.respond"]);

    // Folder and site approvals: Cmd+Escape must not begin deny while card is open.
    for payload in [
        json!({"kind": "access", "path": "/synthetic", "access": "read_write", "choices": ["once", "deny"]}),
        json!({"kind": "network", "host": "test.invalid", "choices": ["once", "deny"]}),
    ] {
        ask_prompt(win, &mut v, true, payload);
        win.update(&mut v, |ws, w, cx| {
            open(ws, w, cx);
            w.focus(&ws.focus, cx);
        })
        .unwrap();
        draw_win(&mut v);
        send_key(&mut v, "cmd-escape", false);
        assert!(
            win.read_with(&v, |ws, _| ws
                .workspace
                .transcript
                .approval_ui
                .denying
                .is_none())
                .unwrap()
        );
        send_key(&mut v, "escape", false);
        assert!(
            win.read_with(&v, |ws, _| !is_open(ws)
                && ws.workspace.transcript.approval_ui.denying.is_none())
                .unwrap()
        );
    }

    // Clarify card: Enter on root focus does not pick a choice while card is open.
    ask_prompt(
        win,
        &mut v,
        false,
        json!({"question": "Proceed?", "choices": ["One", "Two"]}),
    );
    win.update(&mut v, |ws, w, cx| {
        open(ws, w, cx);
        w.focus(&ws.focus, cx);
    })
    .unwrap();
    draw_win(&mut v);
    send_key(&mut v, "enter", false);
    assert!(
        win.read_with(&v, |ws, _| {
            ws.clarify_slot.cursor.is_none()
                && ws.clarify_slot.target.is_none()
                && ws.workspace.transcript.clarify_selections.is_empty()
        })
        .unwrap()
    );
    let _ = std::fs::remove_dir_all(&dir);
}
