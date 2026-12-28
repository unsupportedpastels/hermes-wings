use crate::delete_modal::DeleteSessionState;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};
use gpui::VisualTestContext;

#[gpui::test]
fn menu_keybindings_route_workspace_preserve_composer_edit_and_connect_enter(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::{Focusable, Keystroke};
    use std::{cell::Cell, rc::Rc};
    use wings_composer::{ComposerInputEvent as Ev, model::ComposerMenu as CMn};
    use wings_shell::model::NavDestination as ND;
    install_test_guards();
    let os = cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        crate::bootstrap::install_app_menus(cx);
        cx.platform_info().os
    });
    let win = cx.add_window(|_, cx| {
        let mut ws = LoadedWorkspace::empty(Some("fixture".into()));
        ws.create_new_chat(None);
        WingsWorkspace::from_loaded(ws, ConnectionMode::Fixture, RuntimeOptions::default(), cx)
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let key = |s: &str| Keystroke::parse_with_os(s, os).expect("valid keystroke");
    let send = |c: &mut VisualTestContext, s: &str| {
        c.dispatch_keystroke(win.into(), key(s));
        c.run_until_parked();
    };
    let pal_open = |c: &VisualTestContext| {
        win.read_with(c, |w, _| w.shell.command_palette_open).ok() == Some(true)
    };
    let (gw_sub, tok_sub) = (Rc::new(Cell::new(0usize)), Rc::new(Cell::new(0usize)));
    let (gf, tf) = (gw_sub.clone(), tok_sub.clone());
    let _subs = win
        .update(&mut vcx, |ws, w, cx| {
            w.activate_window();
            let s1 = cx.subscribe(&ws.gateway_input, move |_, _, e, _| {
                if matches!(e, Ev::Submit(_)) {
                    gf.set(gf.get() + 1);
                }
            });
            let s2 = cx.subscribe(&ws.token_input, move |_, _, e, _| {
                if matches!(e, Ev::Submit(_)) {
                    tf.set(tf.get() + 1);
                }
            });
            ws.composer_input
                .update(cx, |i, cx| i.set_text("hello", cx));
            w.focus(&ws.composer_input.read(cx).focus_handle(cx), cx);
            vec![s1, s2]
        })
        .expect("setup focus");
    vcx.run_until_parked();
    // Bound Edit OS actions must not swallow ComposerInput Cmd/Ctrl+A/C.
    send(&mut vcx, "secondary-a");
    send(&mut vcx, "secondary-c");
    let copied = vcx.update(|_, cx| cx.read_from_clipboard().and_then(|i| i.text()));
    assert_eq!(copied.as_deref(), Some("hello"));
    // Cmd/Ctrl+K opens palette from focused ComposerInput, Escape closes it.
    send(&mut vcx, "secondary-k");
    assert!(pal_open(&vcx));
    send(&mut vcx, "escape");
    assert!(!pal_open(&vcx));
    // Sidebar, Overview (Mod+J), Settings, and New Chat each fire once.
    let (sb0, ov0, tb0) = win
        .read_with(&vcx, |w, _| {
            (
                w.shell.sidebar_open,
                w.shell.overview_open,
                w.shell.tabs.len(),
            )
        })
        .unwrap();
    vcx.dispatch_keystroke(win.into(), key("secondary-b"));
    vcx.dispatch_keystroke(win.into(), key("secondary-j"));
    send(&mut vcx, "secondary-,");
    assert_eq!(
        win.read_with(&vcx, |w, _| (
            w.shell.sidebar_open,
            w.shell.overview_open,
            w.shell.active_nav
        ))
        .unwrap(),
        (!sb0, !ov0, ND::Settings)
    );
    vcx.dispatch_keystroke(win.into(), key("secondary-,"));
    send(&mut vcx, "secondary-n");
    assert_eq!(
        win.read_with(&vcx, |w, _| (w.shell.active_nav, w.shell.tabs.len()))
            .unwrap(),
        (ND::Chats, tb0 + 1)
    );
    // Enter in Connect Card inputs is not swallowed; Cmd+K/Escape still work from both.
    let check_pal = |c: &mut VisualTestContext| {
        send(c, "secondary-k");
        assert!(pal_open(c));
        send(c, "escape");
        assert!(!pal_open(c));
    };
    win.update(&mut vcx, |ws, w, cx| {
        ws.connection_mode = ConnectionMode::Disconnected;
        ws.gateway_input
            .update(cx, |i, cx| i.set_text("http://127.0.0.1:8642", cx));
        w.focus(&ws.gateway_input.read(cx).focus_handle(cx), cx);
    })
    .unwrap();
    vcx.run_until_parked();
    send(&mut vcx, "enter");
    assert_eq!(gw_sub.get(), 1);
    check_pal(&mut vcx);
    win.update(&mut vcx, |ws, w, cx| {
        w.focus(&ws.token_input.read(cx).focus_handle(cx), cx);
    })
    .unwrap();
    vcx.run_until_parked();
    send(&mut vcx, "enter");
    assert_eq!(tok_sub.get(), 1);
    check_pal(&mut vcx);
    // Escape closes composer menu without blocking typing, and cancels delete modal.
    win.update(&mut vcx, |w, win, cx| {
        w.connection_mode = ConnectionMode::Fixture;
        w.workspace.composer.open_menu = CMn::Model;
        win.focus(&w.composer_input.focus_handle(cx), cx);
    })
    .unwrap();
    send(&mut vcx, "escape");
    win.update(&mut vcx, |w, win, cx| {
        assert_eq!(w.workspace.composer.open_menu, CMn::None);
        w.composer_input.update(cx, |i, cx| i.set_text("ok", cx));
        w.delete = Some(DeleteSessionState::new("s-1".into(), "Chat".into()));
        win.focus(&w.focus.clone(), cx);
    })
    .unwrap();
    send(&mut vcx, "escape");
    assert!(
        win.read_with(&vcx, |w, cx| w.delete.is_none()
            && w.composer_input.read(cx).text() == "ok")
            .unwrap()
    );
}

#[gpui::test]
fn workspace_actions_open_command_palette_and_enter_skips_disabled(cx: &mut gpui::TestAppContext) {
    macro_rules! b {
        ($($t:tt)*) => {
            $($t)*
        };
    }
    b! {
        use {gpui::{Focusable, Keystroke}, wings_shell::model::{CommandItem, ShellAction}};
        install_test_guards();
        let os = cx.update(|cx| { register_globals(cx, RuntimeOptions::default(), None); cx.platform_info().os });
        let win = cx.add_window(|_, cx| WingsWorkspace::from_loaded(LoadedWorkspace::empty(Some("http://127.0.0.1:8642".into())), ConnectionMode::Connected, RuntimeOptions::default(), cx));
        let (mut vcx, enter) = (VisualTestContext::from_window(win.into(), cx), Keystroke::parse_with_os("enter", os).unwrap());
        win.update(&mut vcx, |ws, w, cx| {
            w.activate_window(); ws.shell.commands.retain(|c| !c.id.starts_with("cmd:"));
            ws.workspace.composer.focused = true; w.focus(&ws.composer_input.read(cx).focus_handle(cx), cx);
            ws.delete = Some(DeleteSessionState::new("s-1".into(), "X".into()));
            ws.handle_shell_action(ShellAction::OpenCommandPalette, w, cx); assert!(!ws.shell.command_palette_open);
            ws.delete = None; ws.handle_shell_action(ShellAction::OpenCommandPalette, w, cx);
            let pal_focused = ws.palette.input().is_some_and(|i| i.focus_handle(cx).is_focused(w));
            assert!(ws.shell.command_palette_open && !ws.workspace.composer.focused && pal_focused);
            assert!(ws.shell.commands.iter().any(|c| c.id == "cmd:connect"));
            ws.handle_shell_action(ShellAction::OpenCommandPalette, w, cx); assert!(ws.shell.command_palette_open);
            let mut dis = CommandItem::new("toggle-sidebar", "Sidebar"); dis.enabled = false;
            ws.shell.commands = vec![dis, CommandItem::new("toggle-overview", "Overview")];
            (ws.shell.sidebar_open, ws.shell.overview_open) = (true, true);
        }).unwrap();
        vcx.dispatch_keystroke(win.into(), enter.clone()); vcx.run_until_parked();
        win.update(&mut vcx, |ws, _, _| { assert!(ws.shell.sidebar_open && ws.shell.command_palette_open); ws.shell.command_selected_index = 1; }).unwrap();
        vcx.dispatch_keystroke(win.into(), enter.clone()); vcx.run_until_parked();
        win.update(&mut vcx, |ws, w, cx| { assert!(!ws.shell.overview_open && !ws.shell.command_palette_open); ws.handle_shell_action(ShellAction::OpenCommandPalette, w, cx); ws.shell.command_query = "zzz-none".into(); }).unwrap();
        vcx.dispatch_keystroke(win.into(), enter); vcx.run_until_parked();
        assert!(win.read_with(&vcx, |ws, _| ws.shell.command_palette_open).unwrap(), "nothing to run");
    }
}

#[gpui::test]
fn mod_shift_t_reopens_closed_tab_and_escape_dismisses_tab_context_menu(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::Keystroke;
    use wings_shell::model::{NavDestination, ShellAction, TabItem};

    install_test_guards();
    let os = cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        cx.platform_info().os
    });
    let win = cx.add_window(|_, cx| {
        let mut ws = LoadedWorkspace::empty(Some("fixture".into()));
        ws.create_new_chat(None);
        WingsWorkspace::from_loaded(ws, ConnectionMode::Fixture, RuntimeOptions::default(), cx)
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let send = |c: &mut VisualTestContext, spec: &str| {
        let ks = Keystroke::parse_with_os(spec, os).expect("valid keystroke");
        c.dispatch_keystroke(win.into(), ks);
        c.run_until_parked();
    };
    win.update(&mut vcx, |ws, w, cx| {
        w.activate_window();
        w.focus(&ws.focus.clone(), cx);
        ws.shell.open_tab(TabItem::new("tab-a", "Alpha"));
        ws.shell.open_tab(TabItem::new("tab-b", "Beta"));
        ws.handle_shell_action(ShellAction::CloseTab("tab-a".into()), w, cx);
        ws.handle_shell_action(ShellAction::CloseTab("tab-b".into()), w, cx);
        assert_eq!(ws.shell.closed_tabs.len(), 2);
        ws.shell
            .apply_action(&ShellAction::OpenTabMenu(ws.shell.tabs[0].id.clone(), None));
        assert!(ws.shell.tab_context_menu.is_some());
    })
    .unwrap();

    // Escape dismisses `tab_context_menu` without altering active nav.
    send(&mut vcx, "escape");
    assert_eq!(
        win.read_with(&vcx, |ws, _| (
            ws.shell.tab_context_menu.clone(),
            ws.shell.active_nav
        ))
        .unwrap(),
        (None, NavDestination::Chats)
    );

    // Mod+Shift+T is suppressed on secondary routes and when command palette is open.
    win.update(&mut vcx, |ws, _, _| {
        ws.shell.active_nav = NavDestination::Settings
    })
    .unwrap();
    send(&mut vcx, "secondary-shift-t");
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.shell.closed_tabs.len())
            .unwrap(),
        2
    );
    win.update(&mut vcx, |ws, _, _| {
        ws.shell.active_nav = NavDestination::Chats;
        ws.shell.command_palette_open = true;
    })
    .unwrap();
    send(&mut vcx, "secondary-shift-t");
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.shell.closed_tabs.len())
            .unwrap(),
        2
    );

    // Mod+Shift+T reopens closed tabs in LIFO order when unsuppressed.
    win.update(&mut vcx, |ws, _, _| ws.shell.command_palette_open = false)
        .unwrap();
    send(&mut vcx, "secondary-shift-t");
    assert_eq!(
        win.read_with(&vcx, |ws, _| (
            ws.shell.active_tab().map(|t| t.id.clone()),
            ws.shell.closed_tabs.len()
        ))
        .unwrap(),
        (Some("tab-b".into()), 1)
    );
    send(&mut vcx, "secondary-shift-t");
    assert_eq!(
        win.read_with(&vcx, |ws, _| (
            ws.shell.active_tab().map(|t| t.id.clone()),
            ws.shell.closed_tabs.len()
        ))
        .unwrap(),
        (Some("tab-a".into()), 0)
    );
}

#[gpui::test]
fn live_pinned_close_tab_skipped_and_reopen_guard_and_visual_tab_order(
    cx: &mut gpui::TestAppContext,
) {
    use crate::globals::ProtocolClientGlobal as Pcg;
    use gpui::Keystroke;
    use tokio::sync::mpsc;
    use wings_composer::model::ComposerMenu;
    use wings_protocol::core::{Client, Phase, Tab};
    use wings_shell::model::{ShellAction, TabItem};

    install_test_guards();
    let os = cx.update(|cx| {
        let opts = RuntimeOptions::default();
        register_globals(cx, opts, None);
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        let (mut t1, mut t2) = (Tab::new(1), Tab::new(2));
        (t1.chat.stored, t1.chat.id) = ("s1".into(), "s1".into());
        (t2.chat.stored, t2.chat.id) = ("s2".into(), "s2".into());
        client.tabs = vec![t1, t2];
        client.selected = 0;
        cx.set_global(Pcg(client));
        cx.platform_info().os
    });
    let win = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            RuntimeOptions::default(),
            cx,
        )
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        w.activate_window();
        ws.shell.tabs = vec![TabItem::new("s1", "One"), TabItem::new("s2", "Two")];
        ws.shell.tabs[0].active = true;
        ws.shell.tabs[1].pinned = true;
        ws.shell.pinned_tab_ids.insert("s2".into());
        ws.live.tab_view_ids.insert("s1".into(), 1);
        ws.live.tab_view_ids.insert("s2".into(), 2);
        // Cmd+1 selects the pinned tab first (visual order: [s2, s1]).
        w.focus(&ws.focus.clone(), cx);
    })
    .unwrap();
    vcx.dispatch_keystroke(
        win.into(),
        Keystroke::parse_with_os("secondary-1", os).unwrap(),
    );
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, w, cx| {
        assert_eq!(cx.global::<Pcg>().0.selected, 1);
        // Re-apply pinned flag and verify live CloseTab skips pinned s2 and records unpinned s1.
        ws.shell.pinned_tab_ids.insert("s2".into());
        ws.handle_shell_action(ShellAction::CloseTab("s2".into()), w, cx);
        assert_eq!(cx.global::<Pcg>().0.tabs.len(), 2);
        assert!(ws.shell.closed_tabs.is_empty());
        ws.handle_shell_action(ShellAction::CloseTab("s1".into()), w, cx);
        assert_eq!(cx.global::<Pcg>().0.tabs.len(), 1);
        assert_eq!(
            ws.shell.closed_tabs.last().map(|e| e.id.as_str()),
            Some("s1")
        );
        // Mod+Shift+T is suppressed while a composer menu is open, and tab_context_menu prunes.
        ws.shell.tab_context_menu = Some("s1".into());
        crate::live_project::live_project_glue::ra::replace_shell_tabs(
            &mut ws.shell,
            vec![TabItem::new("s2", "Two")],
        );
        assert_eq!(ws.shell.tab_context_menu, None);
        ws.workspace.composer.open_menu = ComposerMenu::Model;
    })
    .unwrap();
    vcx.dispatch_keystroke(
        win.into(),
        Keystroke::parse_with_os("secondary-shift-t", os).unwrap(),
    );
    vcx.run_until_parked();
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.shell.closed_tabs.len())
            .unwrap(),
        1
    );
}
