use crate::bootstrap::{
    CloseWindow, CycleSkin, NewChat, NewTab, OpenSettings, ToggleCommandPalette, ToggleOverview,
    ToggleSidebar, ToggleTheme, install_app_menus,
};
use crate::delete_modal::DeleteSessionState;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::rename_modal::RenameSessionState;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};
use gpui::{Focusable, KeyDownEvent, Keystroke, VisualTestContext};
use wings_composer::model::{ComposerAction, ComposerMenu, ComposerState, ModelOption};
use wings_shell::model::{NavDestination, ToastTone};
use wings_sidebar::model::SidebarAction;
fn open_fixture_workspace(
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
#[gpui::test]
fn cmd_t_opens_new_chat_once_and_preserves_cmd_shift_t_theme_toggle(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let os = cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        install_app_menus(cx);
        cx.platform_info().os
    });
    let (win, mut vcx) = open_fixture_workspace(cx);
    let send = |vcx: &mut VisualTestContext, spec: &str| {
        let ks = Keystroke::parse_with_os(spec, os).expect("valid keystroke");
        vcx.dispatch_keystroke(win.into(), ks);
        vcx.run_until_parked();
    };
    let snap = |vcx: &VisualTestContext| {
        win.read_with(vcx, |ws, _| {
            (ws.shell.tabs.len(), ws.theme.is_dark(), ws.shell.active_nav)
        })
        .expect("read workspace")
    };
    let (tabs0, dark0, _) = snap(&vcx);
    // Workspace root focus: secondary-t opens exactly one new chat and focuses composer.
    send(&mut vcx, "secondary-t");
    assert_eq!(snap(&vcx), (tabs0 + 1, dark0, NavDestination::Chats));
    assert!(
        win.update(&mut vcx, |ws, w, cx| {
            ws.composer_input.read(cx).focus_handle(cx).is_focused(w)
        })
        .expect("composer focused")
    );
    // Composer focus: secondary-t opens one new chat; secondary-shift-t is a no-op.
    win.update(&mut vcx, |ws, w, cx| {
        ws.composer_input
            .update(cx, |i, cx| i.set_text("draft", cx));
        w.focus(&ws.composer_input.read(cx).focus_handle(cx), cx);
    })
    .expect("focus composer");
    vcx.run_until_parked();
    send(&mut vcx, "secondary-t");
    assert_eq!(snap(&vcx), (tabs0 + 2, dark0, NavDestination::Chats));
    send(&mut vcx, "secondary-shift-t");
    assert_eq!(snap(&vcx), (tabs0 + 2, dark0, NavDestination::Chats));
    // Workspace root focus: secondary-shift-t leaves theme and tabs unchanged.
    win.update(&mut vcx, |ws, w, cx| w.focus(&ws.focus.clone(), cx))
        .expect("focus root");
    vcx.run_until_parked();
    send(&mut vcx, "secondary-shift-t");
    assert_eq!(snap(&vcx), (tabs0 + 2, dark0, NavDestination::Chats));
    // Secondary navigation returns to Chats when creating a new tab via secondary-t.
    win.update(&mut vcx, |ws, _, cx| {
        ws.shell.active_nav = NavDestination::Settings;
        cx.notify();
    })
    .expect("switch to settings");
    vcx.run_until_parked();
    send(&mut vcx, "secondary-t");
    assert_eq!(snap(&vcx), (tabs0 + 3, dark0, NavDestination::Chats));
    // Rename and delete modals block both secondary-t and direct NewTab menu dispatch.
    for is_rename in [true, false] {
        win.update(&mut vcx, |ws, _, _| {
            ws.rename = is_rename.then(|| RenameSessionState::new("s-1".into(), "A".into()));
            ws.delete = (!is_rename).then(|| DeleteSessionState::new("s-1".into(), "A".into()));
        })
        .expect("open modal");
        send(&mut vcx, "secondary-t");
        vcx.update(|_, cx| cx.dispatch_action(&NewTab));
        vcx.run_until_parked();
        assert_eq!(
            snap(&vcx).0,
            tabs0 + 3,
            "blocked while is_rename={is_rename}"
        );
    }
    win.update(&mut vcx, |ws, _, _| (ws.rename, ws.delete) = (None, None))
        .expect("clear modals");
}
#[gpui::test]
fn key_down_routes_cmd_and_ctrl_t_without_app_menus(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let os = cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        cx.platform_info().os
    });
    let (win, mut vcx) = open_fixture_workspace(cx);
    let send = |vcx: &mut VisualTestContext, spec: &str| {
        let ks = Keystroke::parse_with_os(spec, os).expect("valid keystroke");
        vcx.dispatch_keystroke(win.into(), ks);
        vcx.run_until_parked();
    };
    let snap = |vcx: &VisualTestContext| {
        win.read_with(vcx, |ws, _| (ws.shell.tabs.len(), ws.theme.is_dark()))
            .expect("read workspace")
    };
    let (tabs0, dark0) = snap(&vcx);

    send(&mut vcx, "secondary-t");
    assert_eq!(snap(&vcx), (tabs0 + 1, dark0));
    let (other_t, other_st) = if cfg!(target_os = "macos") {
        ("ctrl-t", "ctrl-shift-t")
    } else {
        ("cmd-t", "cmd-shift-t")
    };
    send(&mut vcx, other_t);
    assert_eq!(snap(&vcx), (tabs0 + 1, dark0));
    send(&mut vcx, "secondary-shift-t");
    assert_eq!(snap(&vcx), (tabs0 + 1, dark0));
    send(&mut vcx, other_st);
    assert_eq!(snap(&vcx), (tabs0 + 1, dark0));
    send(&mut vcx, "secondary-alt-t");
    assert_eq!(snap(&vcx), (tabs0 + 1, dark0));
}
#[gpui::test]
fn mod_w_guards_key_repeat_and_non_native_views(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let os = cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        install_app_menus(cx);
        cx.platform_info().os
    });
    let (win, mut vcx) = open_fixture_workspace(cx);
    win.update(&mut vcx, |ws, w, cx| {
        while ws.shell.tabs.len() < 3 {
            ws.start_new_chat(w, cx);
        }
        w.focus(&ws.focus.clone(), cx);
    })
    .expect("create extra tabs");
    vcx.run_until_parked();
    let tabs = |vcx: &VisualTestContext| {
        win.read_with(vcx, |ws, _| ws.shell.tabs.len())
            .expect("read tabs")
    };
    let tabs0 = tabs(&vcx);
    assert!(tabs0 >= 3);
    let held = |spec: &str, is_held: bool| KeyDownEvent {
        keystroke: Keystroke::parse_with_os(spec, os).expect("valid keystroke"),
        is_held,
        prefer_character_input: false,
    };
    // Key-repeat mod+w (both cmd and ctrl) must not close tabs.
    win.update(&mut vcx, |ws, w, cx| {
        for spec in ["cmd-w", "ctrl-w", "secondary-w"] {
            ws.handle_key_down(&held(spec, true), w, cx);
        }
    })
    .expect("send held mod+w");
    assert_eq!(tabs(&vcx), tabs0);
    // Non-native secondary views (Settings, Agents) must not close hidden chat tabs.
    for nav in [NavDestination::Settings, NavDestination::Agents] {
        win.update(&mut vcx, |ws, w, cx| {
            ws.shell.active_nav = nav;
            for spec in ["cmd-w", "ctrl-w"] {
                ws.handle_key_down(&held(spec, false), w, cx);
            }
        })
        .expect("mod+w on secondary nav");
        vcx.dispatch_keystroke(
            win.into(),
            Keystroke::parse_with_os("secondary-w", os).expect("valid keystroke"),
        );
        vcx.run_until_parked();
        assert_eq!(tabs(&vcx), tabs0, "blocked on {nav:?}");
    }
    // Back on Chats, non-repeat mod+w closes down to a single tab; alt-w does not.
    win.update(&mut vcx, |ws, w, cx| {
        ws.shell.active_nav = NavDestination::Chats;
        ws.handle_key_down(&held("secondary-alt-w", false), w, cx);
    })
    .expect("return to chats");
    assert_eq!(tabs(&vcx), tabs0);
    for expected in (1..tabs0).rev() {
        vcx.dispatch_keystroke(
            win.into(),
            Keystroke::parse_with_os("secondary-w", os).expect("valid keystroke"),
        );
        vcx.run_until_parked();
        assert_eq!(tabs(&vcx), expected);
    }
    vcx.dispatch_keystroke(
        win.into(),
        Keystroke::parse_with_os("secondary-w", os).expect("valid keystroke"),
    );
    vcx.run_until_parked();
    assert_eq!(tabs(&vcx), 1);
}
#[gpui::test]
fn menu_actions_and_shortcuts_skip_workspace_mutations_while_palette_open(
    cx: &mut gpui::TestAppContext,
) {
    install_test_guards();
    let os = cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        install_app_menus(cx);
        cx.platform_info().os
    });
    let (win, mut vcx) = open_fixture_workspace(cx);
    win.update(&mut vcx, |ws, w, cx| {
        while ws.shell.tabs.len() < 2 {
            ws.start_new_chat(w, cx);
        }
        w.focus(&ws.focus.clone(), cx);
    })
    .expect("add second tab");
    vcx.run_until_parked();
    let send = |vcx: &mut VisualTestContext, spec: &str| {
        let ks = Keystroke::parse_with_os(spec, os).expect("valid keystroke");
        vcx.dispatch_keystroke(win.into(), ks);
        vcx.run_until_parked();
    };
    let snap = |vcx: &VisualTestContext| {
        win.read_with(vcx, |ws, _| {
            (
                ws.shell.command_palette_open,
                ws.shell.active_nav,
                ws.shell.tabs.len(),
                ws.shell.active_tab().map(|t| t.id.clone()),
                ws.shell.sidebar_open,
                ws.shell.overview_open,
                ws.workspace.sidebar.search_focused,
            )
        })
        .expect("read workspace")
    };

    // Rename and delete modals still block ToggleCommandPalette and mod+p.
    for is_rename in [true, false] {
        win.update(&mut vcx, |ws, _, _| {
            ws.rename = is_rename.then(|| RenameSessionState::new("s-1".into(), "A".into()));
            ws.delete = (!is_rename).then(|| DeleteSessionState::new("s-1".into(), "A".into()));
        })
        .expect("open modal");
        vcx.dispatch_action(ToggleCommandPalette);
        send(&mut vcx, "secondary-p");
        assert!(!snap(&vcx).0, "modal blocked is_rename={is_rename}");
    }
    win.update(&mut vcx, |ws, _, _| (ws.rename, ws.delete) = (None, None))
        .expect("clear modals");
    send(&mut vcx, "secondary-k");
    let opened = snap(&vcx);
    assert!(opened.0);
    // Direct menu/OS workspace actions are skipped behind an open command palette.
    vcx.dispatch_action(OpenSettings);
    vcx.dispatch_action(NewChat);
    vcx.dispatch_action(NewTab);
    vcx.dispatch_action(ToggleSidebar);
    vcx.dispatch_action(ToggleOverview);
    assert_eq!(snap(&vcx), opened);
    // Bound keystrokes do not mutate workspace state behind an open palette.
    for spec in [
        "secondary-,",
        "secondary-n",
        "secondary-t",
        "secondary-b",
        "secondary-shift-o",
        "secondary-w",
        "secondary-j",
        "secondary-.",
        "secondary-f",
        "ctrl-tab",
    ] {
        send(&mut vcx, spec);
        assert_eq!(snap(&vcx), opened, "{spec} mutated workspace");
    }

    // ToggleCommandPalette (keystroke and action) and Escape still close the palette.
    send(&mut vcx, "secondary-k");
    assert!(!snap(&vcx).0);
    send(&mut vcx, "secondary-k");
    assert!(snap(&vcx).0);
    vcx.dispatch_action(ToggleCommandPalette);
    assert!(!snap(&vcx).0);
    send(&mut vcx, "secondary-k");
    assert!(snap(&vcx).0);
    send(&mut vcx, "escape");
    assert!(!snap(&vcx).0);

    // Once closed, direct menu actions and shortcuts resume normally.
    vcx.dispatch_action(ToggleSidebar);
    assert_eq!(snap(&vcx).4, !opened.4);
    send(&mut vcx, "secondary-b");
    assert_eq!(snap(&vcx).4, opened.4);

    // CloseWindow remains allowed while the command palette is open.
    send(&mut vcx, "secondary-k");
    assert!(snap(&vcx).0);
    vcx.dispatch_action(CloseWindow);
    assert!(cx.update(|cx| cx.windows().is_empty()));
}
#[gpui::test]
fn desktop_aliases_mod_p_mod_j_and_ctrl_tab_route_without_conflicts(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let os = cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        install_app_menus(cx);
        cx.platform_info().os
    });
    let (win, mut vcx) = open_fixture_workspace(cx);
    let ids: Vec<String> = win
        .update(&mut vcx, |ws, w, cx| {
            while ws.shell.tabs.len() < 3 {
                ws.start_new_chat(w, cx);
            }
            let ids: Vec<String> = ws.shell.tabs.iter().map(|t| t.id.clone()).collect();
            ws.handle_shell_action(
                wings_shell::model::ShellAction::SelectTab(ids[0].clone()),
                w,
                cx,
            );
            ids
        })
        .expect("seed tabs");
    vcx.run_until_parked();
    assert_eq!(ids.len(), 3);
    let send = |vcx: &mut VisualTestContext, spec: &str| {
        let ks = Keystroke::parse_with_os(spec, os).expect("valid keystroke");
        vcx.dispatch_keystroke(win.into(), ks);
        vcx.run_until_parked();
    };
    let send_char = |vcx: &mut VisualTestContext, spec: &str| {
        let ks = Keystroke::parse_with_os(spec, os)
            .expect("valid keystroke")
            .with_simulated_ime();
        vcx.dispatch_keystroke(win.into(), ks);
        vcx.run_until_parked();
    };
    let active_id = |vcx: &VisualTestContext| {
        win.read_with(vcx, |ws, _| {
            ws.shell
                .active_tab()
                .map(|t| t.id.clone())
                .unwrap_or_default()
        })
        .expect("active tab")
    };
    let pal_and_ov = |vcx: &VisualTestContext| {
        win.read_with(vcx, |ws, _| {
            (ws.shell.command_palette_open, ws.shell.overview_open)
        })
        .expect("palette and overview")
    };
    let set_focus = |vcx: &mut VisualTestContext, focus_composer: bool| {
        win.update(vcx, |ws, w, cx| {
            if focus_composer {
                w.focus(&ws.composer_input.read(cx).focus_handle(cx), cx);
            } else {
                w.focus(&ws.focus.clone(), cx);
            }
        })
        .expect("set focus");
        vcx.run_until_parked();
    };

    let (other_p, other_j) = if cfg!(target_os = "macos") {
        ("ctrl-p", "ctrl-j")
    } else {
        ("cmd-p", "cmd-j")
    };
    for focus_composer in [false, true] {
        set_focus(&mut vcx, focus_composer);
        // mod+p toggles command palette once, cross-toggles with mod+k, and keeps plain typing.
        send(&mut vcx, "secondary-shift-p");
        send(&mut vcx, "secondary-alt-p");
        assert!(!pal_and_ov(&vcx).0);
        send(&mut vcx, "secondary-p");
        assert!(pal_and_ov(&vcx).0);
        send_char(&mut vcx, "p");
        send_char(&mut vcx, "k");
        assert_eq!(
            win.read_with(&vcx, |ws, _| ws.shell.command_query.clone())
                .expect("query"),
            "pk"
        );
        send(&mut vcx, "secondary-p");
        assert!(!pal_and_ov(&vcx).0);
        set_focus(&mut vcx, focus_composer);
        send(&mut vcx, "secondary-k");
        assert!(pal_and_ov(&vcx).0);
        send(&mut vcx, "secondary-p");
        assert!(!pal_and_ov(&vcx).0);
        set_focus(&mut vcx, focus_composer);
        send(&mut vcx, other_p);
        assert!(!pal_and_ov(&vcx).0);
        send(&mut vcx, "secondary-p");
        assert!(pal_and_ov(&vcx).0);
        send(&mut vcx, "secondary-k");
        assert!(!pal_and_ov(&vcx).0);
        // mod+j toggles overview once; mod+. does nothing here, as on Desktop.
        set_focus(&mut vcx, focus_composer);
        let ov0 = pal_and_ov(&vcx).1;
        send(&mut vcx, "secondary-shift-j");
        send(&mut vcx, "secondary-alt-j");
        assert_eq!(pal_and_ov(&vcx).1, ov0);
        send(&mut vcx, "secondary-j");
        assert_eq!(pal_and_ov(&vcx).1, !ov0);
        send(&mut vcx, "secondary-.");
        assert_eq!(pal_and_ov(&vcx).1, !ov0);
        send(&mut vcx, "secondary-j");
        assert_eq!(pal_and_ov(&vcx).1, ov0);
        send(&mut vcx, "secondary-shift-o");
        assert_eq!(pal_and_ov(&vcx).1, ov0);
        send(&mut vcx, other_j);
        assert_eq!(pal_and_ov(&vcx).1, ov0);
        send(&mut vcx, "secondary-j");
        assert_eq!(pal_and_ov(&vcx).1, !ov0);
        // ctrl+tab / ctrl+shift+tab cycle tabs; cmd+tab / cmd+ctrl+tab / alt combos do not.
        set_focus(&mut vcx, focus_composer);
        assert_eq!(active_id(&vcx), ids[0]);
        for ignored in ["cmd-tab", "cmd-ctrl-tab", "ctrl-alt-tab", "alt-tab"] {
            send(&mut vcx, ignored);
            assert_eq!(active_id(&vcx), ids[0], "{ignored} switched tab");
        }
        send(&mut vcx, "ctrl-tab");
        assert_eq!(active_id(&vcx), ids[1]);
        send(&mut vcx, "ctrl-tab");
        assert_eq!(active_id(&vcx), ids[2]);
        send(&mut vcx, "ctrl-tab");
        assert_eq!(active_id(&vcx), ids[0]);
        send(&mut vcx, "ctrl-shift-tab");
        assert_eq!(active_id(&vcx), ids[2]);
        send(&mut vcx, "ctrl-shift-tab");
        assert_eq!(active_id(&vcx), ids[1]);
        send(&mut vcx, "ctrl-shift-tab");
        assert_eq!(active_id(&vcx), ids[0]);
    }
    // mod+shift+] switches agents, not tabs, as on Desktop.
    send(&mut vcx, "secondary-shift-]");
    assert_eq!(active_id(&vcx), ids[0]);
    send(&mut vcx, "secondary-shift-[");
    assert_eq!(active_id(&vcx), ids[0]);
    let (dark0, skin0) = win
        .read_with(&vcx, |ws, _| (ws.theme.is_dark(), ws.skin.clone()))
        .expect("theme and skin");
    send(&mut vcx, "secondary-shift-t");
    send(&mut vcx, "secondary-shift-s");
    assert_eq!(
        win.read_with(&vcx, |ws, _| (ws.theme.is_dark(), ws.skin.clone()))
            .expect("unchanged theme and skin"),
        (dark0, skin0)
    );
    assert!(
        win.read_with(&vcx, |ws, cx| ws.composer_input.read(cx).text().is_empty())
            .expect("composer untouched")
    );
}

#[gpui::test]
fn toggle_theme_and_cycle_skin_actions_bind_fire_once_and_respect_guards(
    cx: &mut gpui::TestAppContext,
) {
    install_test_guards();
    let os = cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        install_app_menus(cx);
        let keymap = cx.key_bindings();
        let keymap = keymap.borrow();
        assert_eq!(keymap.bindings_for_action(&ToggleTheme).count(), 0);
        assert_eq!(keymap.bindings_for_action(&CycleSkin).count(), 0);
        cx.platform_info().os
    });
    let (win, mut vcx) = open_fixture_workspace(cx);
    let send = |vcx: &mut VisualTestContext, spec: &str| {
        let ks = Keystroke::parse_with_os(spec, os).expect("valid keystroke");
        vcx.dispatch_keystroke(win.into(), ks);
        vcx.run_until_parked();
    };
    let snap = |vcx: &VisualTestContext| {
        win.read_with(vcx, |ws, _| {
            (
                ws.theme.is_dark(),
                ws.skin.clone(),
                ws.shell.tabs.len(),
                ws.shell.active_nav,
            )
        })
        .expect("read workspace")
    };
    let (dark0, skin0, tabs0, _) = snap(&vcx);
    assert_eq!(skin0, "portal");

    // Legacy mod+shift+{t,s} are ignored across root focus, composer focus, and secondary nav.
    send(&mut vcx, "secondary-shift-t");
    send(&mut vcx, "secondary-shift-s");
    assert_eq!(
        snap(&vcx),
        (dark0, "portal".into(), tabs0, NavDestination::Chats)
    );

    win.update(&mut vcx, |ws, w, cx| {
        w.focus(&ws.composer_input.read(cx).focus_handle(cx), cx);
    })
    .expect("focus composer");
    vcx.run_until_parked();
    send(&mut vcx, "secondary-shift-t");
    send(&mut vcx, "secondary-shift-s");
    assert_eq!(
        snap(&vcx),
        (dark0, "portal".into(), tabs0, NavDestination::Chats)
    );

    win.update(&mut vcx, |ws, w, cx| {
        ws.shell.active_nav = NavDestination::Settings;
        w.focus(&ws.focus.clone(), cx);
    })
    .expect("switch to settings");
    vcx.run_until_parked();
    send(&mut vcx, "secondary-shift-t");
    send(&mut vcx, "secondary-shift-s");
    assert_eq!(
        snap(&vcx),
        (dark0, "portal".into(), tabs0, NavDestination::Settings)
    );
    vcx.dispatch_action(ToggleTheme);
    vcx.dispatch_action(CycleSkin);
    assert_eq!(
        snap(&vcx),
        (!dark0, "noir".into(), tabs0, NavDestination::Settings)
    );

    // Blocked while command palette, rename modal, or delete modal is open.
    for mode in 0..3 {
        win.update(&mut vcx, |ws, _, _| {
            ws.shell.command_palette_open = mode == 0;
            ws.rename = (mode == 1).then(|| RenameSessionState::new("s-1".into(), "A".into()));
            ws.delete = (mode == 2).then(|| DeleteSessionState::new("s-1".into(), "A".into()));
        })
        .expect("set guard");
        let before = snap(&vcx);
        vcx.dispatch_action(ToggleTheme);
        vcx.dispatch_action(CycleSkin);
        send(&mut vcx, "secondary-shift-t");
        send(&mut vcx, "secondary-shift-s");
        assert_eq!(snap(&vcx), before, "blocked in mode={mode}");
    }
    win.update(&mut vcx, |ws, _, _| {
        ws.shell.command_palette_open = false;
        (ws.rename, ws.delete) = (None, None);
    })
    .expect("clear guards");
    assert!(
        win.read_with(&vcx, |ws, cx| ws.composer_input.read(cx).text().is_empty())
            .expect("composer untouched")
    );
}

#[test]
fn active_model_action_skips_bare_id_fallback_when_searchable_selected() {
    let row = |id: &str, provider: &str, is_selected: bool| ModelOption {
        id: id.into(),
        display_name: id.into(),
        provider: provider.into(),
        context_label: String::new(),
        is_selected,
        badge: None,
    };
    let mut cp = ComposerState {
        model_id: "m-shared".into(),
        available_models: vec![row("m-shared", "alpha", false)],
        ..ComposerState::default()
    };
    let alpha = Some(ComposerAction::SelectModelFrom {
        provider: "alpha".into(),
        id: "m-shared".into(),
    });
    assert_eq!(super::active_model_action(&cp), alpha);

    cp.searchable_models = vec![row("m-shared", "beta", true)];
    assert_eq!(super::active_model_action(&cp), None);

    cp.available_models[0].is_selected = true;
    assert_eq!(super::active_model_action(&cp), alpha);
}

#[gpui::test]
fn escape_dismisses_sidebar_filter_menu_before_search_and_navigation(
    cx: &mut gpui::TestAppContext,
) {
    install_test_guards();
    let os = cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        cx.platform_info().os
    });
    let (win, mut vcx) = open_fixture_workspace(cx);
    let ok = win.update(&mut vcx, |ws, _, _| {
        ws.shell.sidebar_open = true;
        ws.shell.active_nav = NavDestination::Settings;
        ws.workspace.sidebar.apply(SidebarAction::FocusSearch);
        ws.workspace.sidebar.filter.menu_open = true;
    });
    assert!(ok.is_ok());
    let esc = || Keystroke::parse_with_os("escape", os).unwrap();
    let snap = |vcx: &VisualTestContext| {
        win.read_with(vcx, |ws, _| {
            (
                ws.workspace.sidebar.filter.menu_open,
                ws.workspace.sidebar.search_focused,
                ws.shell.active_nav,
            )
        })
        .unwrap()
    };

    vcx.dispatch_keystroke(win.into(), esc());
    vcx.run_until_parked();
    assert_eq!(snap(&vcx), (false, true, NavDestination::Settings));

    vcx.dispatch_keystroke(win.into(), esc());
    vcx.run_until_parked();
    assert_eq!(snap(&vcx), (false, false, NavDestination::Settings));

    vcx.dispatch_keystroke(win.into(), esc());
    vcx.run_until_parked();
    assert_eq!(snap(&vcx), (false, false, NavDestination::Chats));
    assert!(
        !win.update(&mut vcx, |ws, _, cx| ws.dismiss_transient_overlays(cx))
            .unwrap()
    );
}

#[gpui::test]
fn wake_word_and_speak_replies_stay_off_in_fixture_mode(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
    let (win, mut vcx) = open_fixture_workspace(cx);
    let want = wings_i18n::generated::strings::NOTIFICATIONS_VOICE_UNAVAILABLE;
    for action in [
        ComposerAction::ToggleWakeWord,
        ComposerAction::ToggleSpeakReplies,
    ] {
        win.update(&mut vcx, |ws, _, cx| {
            ws.workspace.composer.open_menu = ComposerMenu::More;
            ws.shell.toasts.clear();
            ws.handle_composer_action(action, cx);
            let composer = &ws.workspace.composer;
            assert_eq!(composer.open_menu, ComposerMenu::None);
            assert!(!composer.wake_word_enabled && !composer.speak_replies);
            assert_eq!(ws.shell.toasts.len(), 1);
            let toast = &ws.shell.toasts[0];
            assert_eq!(toast.tone, ToastTone::Neutral);
            assert_eq!(toast.title, want);
            assert_eq!(toast.message, None);
        })
        .unwrap();
    }
}
#[gpui::test]
fn escape_dismisses_context_usage_panel_before_secondary_navigation(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let os = cx.update(|c| {
        register_globals(c, RuntimeOptions::default(), None);
        c.platform_info().os
    });
    let (win, mut vcx) = open_fixture_workspace(cx);
    let send = |c: &mut VisualTestContext, s: &str| {
        c.dispatch_keystroke(win.into(), Keystroke::parse_with_os(s, os).unwrap());
        c.run_until_parked();
    };
    let snap = |c: &VisualTestContext| {
        win.read_with(c, |w, _| {
            let s = &w.shell;
            let b = (s.command_palette_open, s.status_bar_menu.is_some());
            (b.0, b.1, s.context_usage_panel.is_some(), s.active_nav)
        })
        .unwrap()
    };
    let _ = win.update(&mut vcx, |w, _, _| {
        let (s, p) = (&mut w.shell, Some((1.0, 2.0)));
        (s.active_nav, s.command_palette_open) = (NavDestination::Settings, true);
        (s.status_bar_menu, s.context_usage_panel) = (p, p);
    });
    for (k, want) in [
        ("escape", (false, true, true, NavDestination::Settings)),
        ("escape", (false, false, true, NavDestination::Settings)),
        ("cmd-escape", (false, false, true, NavDestination::Settings)),
        ("escape", (false, false, false, NavDestination::Settings)),
        ("escape", (false, false, false, NavDestination::Chats)),
    ] {
        send(&mut vcx, k);
        assert_eq!(snap(&vcx), want, "key={k}");
    }
    let _ = win.update(&mut vcx, |w, win, cx| {
        assert!(!w.dismiss_transient_overlays(cx));
        w.shell.context_usage_panel = Some((12.0, 34.0));
        win.focus(&w.composer_input.read(cx).focus_handle(cx), cx);
    });
    vcx.run_until_parked();
    send(&mut vcx, "escape");
    assert_eq!(snap(&vcx), (false, false, false, NavDestination::Chats));
}
// Hosted here because `wings-transcript` omits `gpui/test-support` (cf. `fixture_parse_tests.rs`).
#[gpui::test]
fn transcript_wait_row_and_reasoning_scope_render_expected_nodes(cx: &mut gpui::TestAppContext) {
    use gpui::{Context, IntoElement, Modifiers, Render, Window, px, size};
    use std::{cell::RefCell, rc::Rc};
    use wings_transcript::model as tm;
    struct V(tm::TranscriptState, Rc<RefCell<Vec<tm::TranscriptAction>>>);
    impl Render for V {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let log = Rc::clone(&self.1);
            let cb = move |a, _: &mut Window, _: &mut gpui::App| log.borrow_mut().push(a);
            wings_transcript::view::render_transcript(&self.0, &wings_ui::Theme::dark(), cb)
        }
    }
    install_test_guards();
    let mk = |role, id: &str, streaming, txt: &str, rsn: Option<&str>| {
        let mut m = tm::TranscriptMessage::default();
        (m.role, m.id, m.streaming, m.content) = (role, id.into(), streaming, txt.into());
        m.reasoning_summary = rsn.map(str::to_owned);
        m
    };
    let u = mk(tm::MessageRole::User, "u1", false, "hi", None);
    let a = |s, t, r| mk(tm::MessageRole::Assistant, "a1", s, t, r);
    let mut draw = |busy, messages, wait: Option<&str>| {
        let mut st = tm::TranscriptState::default();
        (st.busy, st.messages, st.provider_wait) = (busy, messages, wait.map(str::to_owned));
        let log = Rc::new(RefCell::new(Vec::new()));
        let win = cx.open_window(size(px(800.0), px(400.0)), |_, _| V(st, Rc::clone(&log)));
        let mut vx = VisualTestContext::from_window(win.into(), cx);
        vx.update(|w, app| (w.activate_window(), w.refresh(), w.draw(app).clear(app)));
        let db = vx.debug_bounds("transcript-streaming-cursor");
        if let Some(rc) = vx.debug_bounds("transcript-reasoning-card") {
            let pt = gpui::point(rc.origin.x + px(12.0), rc.center().y);
            vx.simulate_click(pt, Modifiers::none());
        }
        (db.map(|b| f32::from(b.size.height)), log.take())
    };
    let (w, mut tc) = (Some("⚠ stall"), tm::ToolCallItem::default());
    tc.status = tm::ToolCallStatus::Running;
    for (b, s, t, r, pw, blk, want) in [
        (true, true, "P", None, None, 0u8, 0u8),
        (true, true, "P", None, Some(" "), 0, 0),
        (true, true, "P", None, w, 0, 2),
        (true, true, "P", None, w, 1, 0),
        (true, true, "P", None, w, 2, 0),
        (true, true, "P", None, w, 3, 0),
        (true, true, "", None, w, 3, 0),
        (true, true, "", Some("T"), None, 0, 0),
        (true, true, "", Some("T"), Some(" "), 0, 0),
        (true, true, "", Some("T"), w, 0, 2),
        (true, false, "", Some("T"), None, 0, 0),
        (true, false, "", Some("T"), w, 0, 2),
        (false, false, "", Some("T"), w, 0, 0),
    ] {
        let mut m = a(s, t, r);
        match blk {
            1 => m.approval = Some(Default::default()),
            2 => m.clarify = Some(Default::default()),
            3 => m.tool_calls.push(tc.clone()),
            _ => {}
        }
        let got = draw(b, vec![u.clone(), m].into(), pw).0;
        let cls = |v: f32| if v < 20.0 { 1 } else { 2 + u8::from(v < 24.0) };
        assert_eq!(got.map_or(0, cls), want);
    }
    let er = || mk(tm::MessageRole::Assistant, "", false, "", Some("S"));
    for (msgs, id) in [
        (vec![er()], "msg-0-"),
        (vec![u, er()], "msg-1-"),
        (vec![a(false, "", Some("S"))], "a1"),
    ] {
        let want = [tm::TranscriptAction::ToggleReasoning(id.into())];
        assert_eq!(draw(false, msgs.into(), None).1, want);
    }
}
