use super::*;
use gpui::{Focusable, Modifiers, MouseButton, VisualTestContext};

#[gpui::test]
fn typing_from_window_chrome_reaches_only_the_front_chat(cx: &mut TestAppContext) {
    let rig = connected(cx, "chat-type-focus");
    for tab in ["a", "b"] {
        act(cx, rig.main, Act::SelectTab(tab.into()));
        rig.main
            .update(cx, |ws, w, cx| {
                w.activate_window();
                w.focus(&ws.focus, cx);
            })
            .unwrap();
        cx.run_until_parked();
        press(cx, rig.main, "x");
        rig.main
            .update(cx, |ws, w, cx| {
                let chat = ws.front_pane(cx).unwrap();
                assert_eq!(chat.read(cx).composer_input.read(cx).text(), "x");
                assert!(chat.read(cx).composer_input.focus_handle(cx).is_focused(w));
            })
            .unwrap();
    }
}

#[gpui::test]
fn escape_closes_the_sidebar_menu_without_eating_the_next_letter(cx: &mut TestAppContext) {
    use wings_sidebar::model::SidebarAction;
    let rig = connected(cx, "chat-menu-return");
    for tab in ["a", "b"] {
        act(cx, rig.main, Act::SelectTab(tab.into()));
        rig.main
            .update(cx, |ws, w, cx| {
                w.activate_window();
                ws.focus_composer(w, cx);
            })
            .unwrap();
        cx.run_until_parked();
        rig.main
            .update(cx, |ws, w, cx| {
                ws.handle_sidebar_action(
                    SidebarAction::OpenContextMenu {
                        session_id: tab.into(),
                        pinned: false,
                        anchor: gpui::point(gpui::px(200.), gpui::px(200.)),
                    },
                    w,
                    cx,
                )
            })
            .unwrap();
        cx.run_until_parked();
        rig.main
            .read_with(cx, |ws, _| {
                assert!(ws.workspace.sidebar.context_menu.is_some())
            })
            .unwrap();
        press(cx, rig.main, "escape");
        rig.main
            .update(cx, |ws, w, cx| {
                assert!(ws.workspace.sidebar.context_menu.is_none());
                assert!(
                    ws.front_pane(cx)
                        .unwrap()
                        .read(cx)
                        .composer_input
                        .focus_handle(cx)
                        .is_focused(w)
                );
            })
            .unwrap();
        press(cx, rig.main, "x");
        rig.main
            .read_with(cx, |ws, cx| {
                assert_eq!(
                    ws.front_pane(cx)
                        .unwrap()
                        .read(cx)
                        .composer_input
                        .read(cx)
                        .text(),
                    "x"
                )
            })
            .unwrap();
    }
}

#[gpui::test]
fn a_waiting_row_keeps_its_chat_when_the_front_changes_during_the_click(cx: &mut TestAppContext) {
    let mut rig = connected(cx, "chat-plugin-row");
    let win = rig.main;
    let [left, right] = win
        .read_with(cx, |root, _| {
            let host = root.live.splits.as_ref().unwrap().host.as_ref().unwrap();
            ["a", "b"].map(|s| host.chat(root.live.tab_view_ids[s]))
        })
        .unwrap();
    let mut v = VisualTestContext::from_window(win.into(), cx);
    cx.update(crate::plugin_host::tests::hold_discovery);
    act(cx, win, Act::SelectTab("a".into()));
    v.update(|w, cx| w.focus(&left.read(cx).composer_input.focus_handle(cx), cx));
    v.simulate_keystrokes("a b c enter");
    v.run_until_parked();
    act(cx, win, Act::SelectTab("b".into()));
    sync(cx, win);
    cx.read_global::<Pcg, _>(|g, _| assert!(g.0.has_waiting(), "gate {:?}", g.0.send_gate()));
    left.read_with(cx, |ws, _| {
        assert_eq!(ws.workspace.composer.queue_ui.waiting.len(), 1)
    });
    assert!(v.debug_bounds("composer-waiting-row").is_some());
    assert!(v.debug_bounds("composer-skip-plugins").is_none());
    v.background_executor.advance_clock(Duration::from_secs(4));
    v.run_until_parked();
    cx.read_global::<Pcg, _>(|g, _| assert!(g.0.waiting_for_plugin.is_some()));
    sync(cx, win);
    let p = v
        .debug_bounds("composer-skip-plugins")
        .expect("delayed action")
        .center();
    left.read_with(cx, |ws, _| {
        assert!(ws.transcript_scroll.bounds().right() > p.x)
    });
    right.read_with(cx, |ws, _| {
        assert!(ws.workspace.composer.queue_ui.waiting.is_empty())
    });
    v.simulate_mouse_move(p, None, Modifiers::none());
    v.simulate_mouse_down(p, MouseButton::Left, Modifiers::none());
    act(cx, win, Act::SelectTab("b".into()));
    v.simulate_mouse_up(p, MouseButton::Left, Modifiers::none());
    v.run_until_parked();
    let sent = std::iter::from_fn(|| rig.wire.try_recv().ok())
        .filter_map(|c| match c {
            Command::Rpc { method, params, .. } if method == "prompt.submit" => {
                Some((params["session_id"].clone(), params["text"].clone()))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(sent, [(json!("rt:a"), json!("abc"))]);
}

#[gpui::test]
fn a_pane_popup_returns_to_its_editor_after_an_outside_click(cx: &mut TestAppContext) {
    use wings_composer::model::{ComposerMenu, EffortLevel};
    let rig = connected(cx, "chat-effort-return");
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    for tab in ["a", "b"] {
        act(cx, rig.main, Act::SelectTab(tab.into()));
        let pane = rig
            .main
            .update(cx, |ws, w, cx| {
                w.activate_window();
                ws.focus_composer(w, cx);
                ws.front_pane(cx).unwrap()
            })
            .unwrap();
        v.run_until_parked();
        pane.update(cx, |chat, cx| {
            chat.workspace.composer.effort_levels = vec![EffortLevel::Low, EffortLevel::High];
            chat.workspace.composer.open_menu = ComposerMenu::Effort;
            cx.notify();
        });
        v.run_until_parked();
        let p = gpui::point(gpui::px(6.), gpui::px(6.));
        v.simulate_mouse_move(p, None, Modifiers::none());
        v.simulate_mouse_down(p, MouseButton::Left, Modifiers::none());
        v.simulate_mouse_up(p, MouseButton::Left, Modifiers::none());
        v.run_until_parked();
        v.update(|w, cx| {
            let chat = pane.read(cx);
            assert_eq!(chat.workspace.composer.open_menu, ComposerMenu::None);
            assert!(chat.composer_input.focus_handle(cx).is_focused(w));
        });
        press(cx, rig.main, "x");
        pane.read_with(cx, |chat, cx| {
            assert_eq!(chat.composer_input.read(cx).text(), "x")
        });
    }
}

#[gpui::test]
fn a_confirmation_on_either_side_owns_window_shortcuts(cx: &mut TestAppContext) {
    use wings_shell::model::NavDestination;
    use wings_transcript::model::{ApprovalUiAction, TranscriptAction};
    let rig = connected(cx, "chat-confirm-keys");
    for tab in ["a", "b"] {
        act(cx, rig.main, Act::SelectTab(tab.into()));
        let pane = rig
            .main
            .update(cx, |root, w, cx| {
                let view = root.front_chat().unwrap();
                cx.update_global::<Pcg, _>(|g, _| {
                    let i = g.0.index_of(view).unwrap();
                    let t = &mut g.0.tabs[i];
                    t.chat.ask(
                        json!("p0"),
                        Some(t.chat.generation),
                        true,
                        json!({"command":"check","choices":["once","session","always","deny"]}),
                    );
                    t.invalidate_pane();
                });
                w.activate_window();
                w.focus(&root.focus, cx);
                root.front_pane(cx).unwrap()
            })
            .unwrap();
        sync(cx, rig.main);
        let mut v = VisualTestContext::from_window(rig.main.into(), cx);
        v.update(|w, cx| {
            pane.update(cx, |ws, cx| {
                let card = ws
                    .workspace
                    .transcript
                    .messages
                    .iter()
                    .find_map(|m| m.approval.as_ref())
                    .unwrap();
                let action = ApprovalUiAction::AskAlways(card.id.clone());
                ws.handle_transcript_action_in(TranscriptAction::ApprovalUi(action), w, cx);
                cx.notify();
            })
        });
        v.run_until_parked();
        let open = |cx: &TestAppContext| {
            pane.read_with(cx, |ws, _| {
                ws.workspace.transcript.approval_ui.confirm.is_some()
            })
        };
        assert!(open(cx));
        v.simulate_keystrokes("secondary-,");
        v.run_until_parked();
        rig.main
            .read_with(cx, |root, _| {
                assert_eq!(root.shell.active_nav, NavDestination::Chats)
            })
            .unwrap();
        assert!(open(cx));
        press(cx, rig.main, "escape");
        assert!(!open(cx));
    }
}

#[gpui::test]
fn group_headers_still_show_the_tab_menu_and_dismiss_it_on_outside_click(cx: &mut TestAppContext) {
    let rig = connected(cx, "group-header-menu");
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    let none = Modifiers::none();
    for name in ["portal-tab-a", "portal-tab-b"] {
        let p = v.debug_bounds(name).unwrap().center();
        v.simulate_mouse_move(p, None, none);
        v.simulate_mouse_down(p, MouseButton::Right, none);
        v.simulate_mouse_up(p, MouseButton::Right, none);
        v.run_until_parked();
        rig.main
            .read_with(cx, |ws, _| assert!(ws.shell.tab_context_menu.is_some()))
            .unwrap();
        assert!(v.debug_bounds("portal-tab-context-menu").is_some());
        let outside = gpui::point(gpui::px(6.), gpui::px(6.));
        v.simulate_click(outside, none);
        v.run_until_parked();
        rig.main
            .read_with(cx, |ws, _| assert!(ws.shell.tab_context_menu.is_none()))
            .unwrap();
    }
}
