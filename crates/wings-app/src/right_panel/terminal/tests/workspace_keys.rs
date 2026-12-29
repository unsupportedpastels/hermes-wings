use super::*;
use wings_shell::model::ShellAction;
use wings_shell::tab_bar::CMD_VIEW_TERMINAL;

#[gpui::test]
fn view_opens_the_embedded_shell_without_a_saved_chat(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = open_window(cx, &gateway, &dir.str());
    act(&win, &mut vcx, |ws, w, cx| {
        ws.workspace.active_session_id = None;
        ws.handle_shell_action(ShellAction::ToggleTabMenu, w, cx);
    });
    let row = vcx
        .debug_bounds("portal-view-terminal")
        .expect("Terminal in View");
    vcx.simulate_mouse_move(row.center(), None, Modifiers::none());
    vcx.simulate_mouse_down(row.center(), MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_up(row.center(), MouseButton::Left, Modifiers::none());
    until(&win, &mut vcx, "the prompt", is_open);
    act(&win, &mut vcx, |ws, w, cx| {
        assert!(!ws.shell.tab_menu_open);
        assert!(has_focus(ws, w, cx));
        ws.handle_shell_action(ShellAction::RunCommand(CMD_VIEW_TERMINAL.into()), w, cx);
        assert_eq!(state(ws).front(), None);
    });
    let dials = gateway.seen("/api/host-terminal");
    assert_eq!(dials.len(), 1);
    assert_eq!(dials[0].query["profile"], "default");
    assert_eq!(gateway.host().running(), 1);
}

#[gpui::test]
fn palette_toggles_the_same_terminal_twice(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = open_window(cx, &gateway, &dir.str());
    act(&win, &mut vcx, |ws, w, cx| ws.toggle_command_palette(w, cx));
    vcx.simulate_input("toggle terminal");
    for visible in [true, false] {
        vcx.simulate_keystrokes("enter");
        act(&win, &mut vcx, |ws, w, cx| {
            use gpui::Focusable;
            assert!(ws.shell.command_palette_open);
            assert!(
                ws.palette
                    .input()
                    .expect("search")
                    .focus_handle(cx)
                    .is_focused(w)
            );
            assert_eq!(state(ws).front() == Some(Tool::Terminal), visible);
            let mut items = ws
                .shell
                .commands
                .iter()
                .filter(|c| c.action == Some("view.showTerminal") || c.id == CMD_VIEW_TERMINAL);
            let item = items.next().expect("terminal toggle");
            assert_eq!(
                item.detail.as_deref(),
                Some(if visible { "on" } else { "off" })
            );
            assert!(items.next().is_none());
        });
        if visible {
            until(&win, &mut vcx, "the prompt", is_open);
        }
    }
    assert_eq!(gateway.seen("/api/host-terminal").len(), 1);
    assert_eq!(gateway.host().running(), 1);
}

#[gpui::test]
fn terminal_shortcut_uses_the_displayed_agent_not_a_cached_twin(cx: &mut TestAppContext) {
    use wings_protocol::sidebar_model::SidebarSession;
    let (gateway, dir, other) = (Gateway::start(), Dir::new(), Dir::new());
    let (win, mut vcx) = open_window(cx, &gateway, &dir.str());
    act(&win, &mut vcx, |ws, w, cx| {
        use wings_protocol::core::{Phase, Tab};
        ws.workspace.active_profile = "default".into();
        ws.live.last_timeline_rev = Some((123, 1, 1));
        ws.live_draft = Some((ws.live.connection_generation, 123, String::new()));
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            g.0.phase = Phase::Setup;
            g.0.connect(gateway.connection());
            g.0.phase = Phase::Online;
            let mut tab = Tab::default();
            tab.view_id = 123;
            tab.profile = "default".into();
            tab.chat.stored = "s1".into();
            g.0.tabs.push(tab);
        });
        ws.live.cached_project_sessions.insert(
            ("other".into(), "project".into()),
            vec![SidebarSession {
                id: "s1".into(),
                profile: Some("other".into()),
                cwd: Some(other.str()),
                ..SidebarSession::default()
            }],
        );
        w.focus(&ws.focus, cx);
    });
    vcx.simulate_keystrokes("ctrl-`");
    until(&win, &mut vcx, "the prompt", is_open);
    let dials = gateway.seen("/api/host-terminal");
    assert_eq!(dials.len(), 1);
    assert_eq!(dials[0].query["profile"], "default");
    assert_eq!(dials[0].query["cwd"], dir.str());

    // Keep the rendered tab but replace its transport before a new command.
    let peer = Gateway::start();
    act(&win, &mut vcx, |ws, _, _| {
        ws.secondary
            .upstream()
            .set_connection(Some(peer.connection()));
    });
    vcx.simulate_keystrokes("ctrl-shift-`");
    act(&win, &mut vcx, |ws, _, _| assert_eq!(count(ws), 1));
    assert!(peer.seen("/api/host-terminal").is_empty());
}

#[gpui::test]
fn hidden_terminal_sheet_does_not_accept_close_or_invert_the_toggle(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = terminal_window(cx, &gateway, &dir);
    vcx.simulate_resize(gpui::size(px(800.0), px(800.0)));
    act(&win, &mut vcx, |ws, w, cx| w.focus(&ws.focus, cx));
    act(&win, &mut vcx, |ws, w, cx| {
        assert!(!ws.shell.narrow.is_wide());
        if ws.shell.shows(wings_shell::narrow::Side::Right) {
            ws.handle_shell_action(ShellAction::ToggleOverview, w, cx);
        }
    });
    act(&win, &mut vcx, |ws, _, _| {
        assert!(!ws.shell.shows(wings_shell::narrow::Side::Right));
        assert_eq!(count(ws), 1);
    });
    vcx.simulate_keystrokes("ctrl-shift-w");
    act(&win, &mut vcx, |ws, _, _| assert_eq!(count(ws), 1));
    vcx.simulate_keystrokes("ctrl-`");
    act(&win, &mut vcx, |ws, _, _| {
        assert!(ws.shell.shows(wings_shell::narrow::Side::Right));
        assert_eq!(state(ws).front(), Some(Tool::Terminal));
    });
    assert_eq!(gateway.seen("/api/host-terminal").len(), 1);
}

#[gpui::test]
fn terminal_shortcuts_cycle_and_close_while_typing_in_the_shell(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = terminal_window(cx, &gateway, &dir);
    let active = |vcx: &mut Vcx| {
        act(&win, vcx, |ws, w, cx| {
            assert!(has_focus(ws, w, cx));
            state(ws).terminal.active
        })
    };
    let first = active(&mut vcx);
    vcx.simulate_keystrokes("ctrl-shift-`");
    until(&win, &mut vcx, "another prompt", |ws, cx| {
        count(ws) == 2 && is_open(ws, cx)
    });
    let second = active(&mut vcx);
    assert_ne!(first, second);
    vcx.simulate_keystrokes("ctrl-shift-up");
    assert_eq!(active(&mut vcx), first);
    vcx.simulate_keystrokes("ctrl-shift-down");
    assert_eq!(active(&mut vcx), second);
    vcx.simulate_keystrokes("ctrl-shift-w");
    until(&win, &mut vcx, "shell ended", |_, _| {
        gateway.host().ended() == 1
    });
    assert_eq!(active(&mut vcx), first);
    assert_eq!(gateway.host().typed(), b"");
}
