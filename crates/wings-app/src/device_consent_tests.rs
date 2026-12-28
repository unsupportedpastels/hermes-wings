use super::*;
use crate::plugin_overlay;
use crate::secret_prompt_modal::tests::{click, open, show as show_tab};
use crate::workspace::sounds_glue::snapshot_live_client;
use gpui::{
    MouseClickEvent, MouseDownEvent, Point, TestAppContext, VisualTestContext, WindowHandle, px,
};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;
use wings_composer::model::ComposerMenu;
use wings_sidebar::model::SidebarAction;
use wings_webview::plugin_overlay::{OverlayVisibility, RecordingOverlayLayer};

/// Draws a frame, then lets half a second go by.
fn settle(cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        window.activate_window();
        window.refresh();
        window.draw(cx).clear(cx);
    });
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(500));
}

fn ask(key: u64, session: &str) -> DeviceAsk {
    DeviceAsk {
        key,
        slot: 0,
        machine: "https://gateway.invalid".into(),
        profile: Some("work".into()),
        session: session.into(),
        summary: "rm\u{202e} -rf\n synthetic".into(),
    }
}

fn set(cx: &mut VisualTestContext, asks: Vec<DeviceAsk>) {
    let view = DeviceView {
        asks,
        machine: Some("https://gateway.invalid".into()),
        ..Default::default()
    };
    cx.update(|_, cx| show(view, cx));
    cx.run_until_parked();
}

const CARD: &str = "device-consent-card";

#[gpui::test]
fn a_card_shows_only_in_its_own_chat_and_marks_the_others(cx: &mut TestAppContext) {
    let (win, mut cx, _rx) = open(cx);
    let cx = &mut cx;
    set(cx, vec![ask(1, "s2")]);
    show_tab(win, cx, 0);
    assert!(cx.debug_bounds(CARD).is_none(), "another chat's");
    cx.update(|_, cx| {
        let client = &cx.global::<Pcg>().0;
        assert!(client.tabs[1].needs_input() && !client.tabs[0].needs_input());
        let seen = snapshot_live_client(client, true, &HashMap::new());
        let title = "Let work on gateway.invalid use this computer?";
        assert_eq!(seen.prompts.len(), 1);
        assert_eq!(seen.prompts[0].detail, title, "never the command");
        assert!(!format!("{:?}", seen.prompts).contains("synthetic"));
    });
    show_tab(win, cx, 1);
    assert!(cx.debug_bounds(CARD).is_some());
    set(cx, Vec::new());
    assert!(cx.debug_bounds(CARD).is_none());
    cx.update(|_, cx| assert!(!cx.global::<Pcg>().0.tabs[1].needs_input()));
}

#[test]
fn the_gateways_text_cannot_hide_or_reorder_and_only_a_mouse_answers() {
    assert_eq!(plain(&ask(1, "s").summary), "rm -rf synthetic");
    assert!(by_mouse(&ClickEvent::Mouse(Default::default())));
    assert!(!by_mouse(&ClickEvent::Keyboard(Default::default())));
}

#[gpui::test]
fn the_agents_menu_opens_its_switch_and_only_for_an_agent_elsewhere(cx: &mut TestAppContext) {
    let (win, mut cx, _rx) = open(cx);
    let cx = &mut cx;
    let menu = |ws: &mut Ws, window: &mut gpui::Window, cx: &mut Context<Ws>, action| {
        ws.handle_sidebar_action(action, window, cx);
    };
    win.update(cx, |ws, window, cx| {
        let at = Point::new(px(4.0), px(4.0));
        menu(
            ws,
            window,
            cx,
            SidebarAction::OpenAgentMenu("work".into(), at),
        );
        assert!(ws.workspace.sidebar.menu_agent_elsewhere);
        menu(ws, window, cx, SidebarAction::AgentComputer("work".into()));
        assert!(ws.live.secret_prompts.device.is_open());
    })
    .unwrap();
    cx.run_until_parked();
    assert!(cx.debug_bounds("device-page-switch").is_some());
    cx.simulate_keystrokes("space enter");
    assert!(cx.debug_bounds("device-page").is_some(), "keys do nothing");
    click(cx, "device-page-close");
    assert!(cx.debug_bounds("device-page").is_none());
}

#[test]
fn no_page_can_reach_the_question_or_the_switch() {
    let upstream = crate::upstream::GatewayPortalUpstream::offline();
    for method in [
        "userDevice.get",
        "userDevice.set",
        "userDevice.setMode",
        "userDevice.request",
        "userDevice.decide",
        "device.authorize",
        "device.exec",
    ] {
        let args = [serde_json::json!({"profile": "work", "mode": "on"})];
        assert!(
            upstream.handle_bridge_call(method, &args).is_none(),
            "{method}"
        );
    }
}

/// Whether a click right now on the card `key` would allow.
fn admits(win: WindowHandle<Ws>, cx: &mut VisualTestContext, key: u64, first: bool) -> bool {
    let down = MouseDownEvent {
        first_mouse: first,
        ..Default::default()
    };
    let up = Default::default();
    let click = ClickEvent::Mouse(MouseClickEvent { down, up });
    win.update(cx, |ws, window, cx| {
        let guard = &ws.live.secret_prompts.device.guard;
        guard.admits(key, &click, window, cx)
    })
    .unwrap()
}

#[gpui::test]
fn allow_waits_until_the_same_question_stood_still_in_front(cx: &mut TestAppContext) {
    let (win, mut cx, _rx) = open(cx);
    let cx = &mut cx;
    cx.update(|window, _| window.activate_window());
    show_tab(win, cx, 0);
    set(cx, vec![ask(1, "s1")]);
    assert!(!admits(win, cx, 1, false), "just appeared");
    settle(cx);
    assert!(admits(win, cx, 1, false));
    assert!(
        !admits(win, cx, 1, true),
        "a click that brings the window forward"
    );

    // Another agent's card in its place.
    let place = cx.debug_bounds("device-consent-allow").unwrap();
    let mut other = ask(2, "s1");
    other.profile = Some("play".into());
    set(cx, vec![other.clone()]);
    assert_eq!(cx.debug_bounds("device-consent-allow"), Some(place));
    assert!(!admits(win, cx, 2, false) && !admits(win, cx, 1, false));
    settle(cx);
    assert!(admits(win, cx, 2, false));

    // The same question, but about somebody else or something else.
    other.profile = Some("third".into());
    set(cx, vec![other.clone()]);
    assert!(!admits(win, cx, 2, false), "changed agent");
    settle(cx);

    // A second card pushes the first one up.
    set(cx, vec![other.clone(), ask(3, "s1")]);
    assert!(!admits(win, cx, 2, false), "moved");
    settle(cx);
    assert!(admits(win, cx, 2, false));

    // Something of the app was open over it.
    let menu = |ws: &mut Ws, open| ws.workspace.composer.open_menu = open;
    for open in [ComposerMenu::Model, ComposerMenu::None] {
        win.update(cx, |ws, _, cx| {
            menu(ws, open);
            cx.notify();
        })
        .unwrap();
        cx.run_until_parked();
        assert!(!admits(win, cx, 2, false), "{open:?}");
        if open == ComposerMenu::Model {
            settle(cx);
            assert!(!admits(win, cx, 2, false), "still open");
        }
    }
    settle(cx);

    // The user looked at another chat in between.
    show_tab(win, cx, 1);
    show_tab(win, cx, 0);
    assert!(cx.debug_bounds(CARD).is_some());
    assert!(!admits(win, cx, 2, false), "appeared again");
    settle(cx);
    cx.deactivate_window();
    assert!(!admits(win, cx, 2, false), "another window is in front");
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    assert!(!admits(win, cx, 2, false), "just came forward");
    settle(cx);
    assert!(admits(win, cx, 2, false));
}

#[gpui::test]
fn stop_takes_the_card_off_the_screen(cx: &mut TestAppContext) {
    let (win, mut cx, _rx) = open(cx);
    let cx = &mut cx;
    show_tab(win, cx, 0);
    set(cx, vec![ask(1, "s1"), ask(2, "s2")]);
    assert!(cx.debug_bounds(CARD).is_some());
    cx.update(|window, cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.stop());
        window.refresh();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds(CARD).is_none());
    cx.update(|_, cx| assert!(cx.global::<Pcg>().0.tabs[1].needs_input()));
}

#[gpui::test]
fn nothing_of_a_plugin_is_drawn_over_the_card_or_the_switch(cx: &mut TestAppContext) {
    let (win, mut cx, _rx) = open(cx);
    let cx = &mut cx;
    show_tab(win, cx, 0);
    let layer = RecordingOverlayLayer::default();
    let draw = |cx: &mut VisualTestContext| {
        for _ in 0..3 {
            cx.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            });
            cx.run_until_parked();
        }
    };
    win.update(cx, |ws, window, cx| {
        let run: Rc<dyn Fn(String)> = Rc::new(|_| {});
        plugin_overlay::attach(ws, Box::new(layer.clone()), run, cx);
        let demand = r#"{"type":"demand","used":true,"activity":true}"#;
        plugin_overlay::handle_message(ws, demand, window, cx);
        ws.push_toast("a plugin's words", None, ToastTone::Neutral);
    })
    .unwrap();
    draw(cx);
    let seen = || layer.0.borrow().visibility;
    assert_eq!(seen(), OverlayVisibility::Shown);
    assert!(cx.debug_bounds("portal-toast-stack").is_some());

    set(cx, vec![ask(1, "s1")]);
    draw(cx);
    assert_eq!(seen(), OverlayVisibility::Covered);
    assert!(cx.debug_bounds("portal-toast-stack").is_none());
    // Only what is said about a question shows beside one, and never over the card.
    let about = |cx: &mut VisualTestContext, on: bool| {
        win.update(cx, |ws, _, cx| {
            ws.shell.toasts[0].about_question = on;
            cx.notify();
        })
        .unwrap();
    };
    about(cx, true);
    draw(cx);
    let toast = cx.debug_bounds("portal-toast-stack").unwrap();
    assert!(toast.bottom() <= cx.debug_bounds(CARD).unwrap().top());
    about(cx, false);

    set(cx, Vec::new());
    draw(cx);
    assert!(cx.debug_bounds("portal-toast-stack").is_some(), "it waited");
    assert_eq!(seen(), OverlayVisibility::Shown);
    win.update(cx, |ws, window, cx| {
        crate::device_page::open(ws, "work", window, cx)
    })
    .unwrap();
    draw(cx);
    assert_eq!(seen(), OverlayVisibility::Covered);
    assert!(cx.debug_bounds("portal-toast-stack").is_none());
}

#[gpui::test]
fn an_agent_that_became_allowed_is_announced_once_whatever_the_settings(cx: &mut TestAppContext) {
    let (win, mut cx, _rx) = open(cx);
    let cx = &mut cx;
    let allowed = |seq, profile: Option<&str>| Allowed {
        seq,
        machine: "https://gateway.invalid".into(),
        profile: profile.map(str::to_owned),
    };
    let titles = |cx: &mut VisualTestContext| -> Vec<String> {
        win.read_with(cx, |ws, _| {
            let toasts = ws.shell.toasts.iter();
            toasts.map(|toast| toast.title.clone()).collect()
        })
        .unwrap()
    };
    let mut view = DeviceView {
        allowed: vec![allowed(7, Some("work"))],
        ..Default::default()
    };
    cx.update(|_, cx| show(view.clone(), cx));
    cx.run_until_parked();
    let first = "work on gateway.invalid can now use this computer";
    assert_eq!(titles(cx), [first]);
    view.allowed.push(allowed(9, None));
    view.save_failures = 1;
    cx.update(|_, cx| show(view.clone(), cx));
    cx.run_until_parked();
    let second = "An agent on gateway.invalid can now use this computer";
    assert!(titles(cx).iter().filter(|title| *title == first).count() == 1);
    assert!(titles(cx).iter().any(|title| title == second));

    // Notifications are off and the window is in front.
    let mut state = native_notify::NativeNotifyState::default();
    state.prefs.enabled = false;
    let front = native_notify::NotifyWindowContext {
        window_active: true,
        window_visible: true,
        ..Default::default()
    };
    let notice = allowed_notice(&view.allowed[0], first);
    let now = std::time::Instant::now();
    let sent = state.prepare_notification(notice, &front, 0, None, &[], now);
    assert_eq!(sent.expect("sent").notification.title.as_ref(), first);
}

#[test]
fn names_lose_what_does_not_show() {
    let all = "a\u{3164}\u{ffa0}\u{2800}\u{e0041}\u{fe0f}\u{180b}\u{17b4}\u{fff9}\u{202e}b";
    assert_eq!(plain(all), "ab");
    assert_eq!(plain("\u{3164}\u{2800}"), "");
    assert_eq!(plain("Zoë 東京 \u{5d0}"), "Zoë 東京 \u{5d0}");
}

#[test]
fn only_a_delete_or_rename_of_an_agent_touches_its_answer() {
    let name = |method, path| changed_profile(method, path);
    assert_eq!(
        name("DELETE", "/api/profiles/my%20bot/").as_deref(),
        Some("my bot")
    );
    assert_eq!(name("PATCH", "/api/profiles/work").as_deref(), Some("work"));
    for (method, path) in [
        ("GET", "/api/profiles/work"),
        ("DELETE", "/api/profiles"),
        ("DELETE", "/api/profiles/work/soul"),
        ("DELETE", "/api/profilesx/work"),
    ] {
        assert_eq!(name(method, path), None, "{method} {path}");
    }
}

/// Whatever the status strip and the chat hold, the card stays above both, in the smallest
/// window too, and its buttons are what a click there reaches.
#[gpui::test]
fn the_status_strip_and_the_tool_rows_leave_the_card_in_sight(cx: &mut TestAppContext) {
    use wings_protocol::core::status_stack::{
        BackgroundProcess, BackgroundState, PreviewArtifact, TodoItem, TodoStatus,
    };
    let (win, mut cx, _rx) = open(cx);
    let cx = &mut cx;
    cx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            let chat = &mut g.0.tabs[0].chat;
            let stack = &mut chat.status_stack;
            for n in 0..30 {
                let (id, title) = (format!("n{n}"), format!("item {n}"));
                stack.background.push(BackgroundProcess {
                    id: id.clone(),
                    title: title.clone(),
                    state: BackgroundState::Running,
                    exit_code: None,
                    output: None,
                });
                stack.previews.push(PreviewArtifact {
                    id: id.clone(),
                    label: title.clone(),
                    target: "http://127.0.0.1:1".into(),
                    cwd: ".".into(),
                });
                stack.todos.push(TodoItem {
                    id,
                    content: title,
                    parent: None,
                    status: TodoStatus::Pending,
                });
            }
            for n in 0..40 {
                let id = format!("t{n}");
                let args = serde_json::json!({"command": "ls", "device": "user"});
                let call = serde_json::json!({"tool_id": id, "name": "terminal", "args": args});
                chat.receive(&serde_json::json!({"type": "tool.start", "payload": call}));
            }
        });
    });
    show_tab(win, cx, 0);
    set(cx, vec![ask(1, "s1")]);
    let sizes = [
        (1_440.0, 900.0, 1.0),
        (900.0, 600.0, 1.0),
        (720.0, 520.0, 1.0),
        (1_440.0, 900.0, 1.75),
    ];
    for (width, height, zoom) in sizes {
        wings_ui::scale::set_interface_scale(zoom);
        for hidden in [false, true] {
            win.update(cx, |ws, _, cx| {
                cx.update_global::<Pcg, _>(|g, _| g.0.show_tool_activity = !hidden);
                ws.project_client_now(cx);
                let composer = &mut ws.workspace.composer;
                composer.status_drawer_open = true;
                composer.status_stack_expanded = true;
                composer.todos_expanded = true;
                cx.notify();
            })
            .unwrap();
            cx.simulate_resize(gpui::size(gpui::px(width), gpui::px(height)));
            settle(cx);
            settle(cx);
            let what = format!("{width}x{height} at {zoom}, tool rows hidden: {hidden}");
            assert_eq!(wings_ui::scale::interface_scale(), zoom, "{what}");
            let card = cx.debug_bounds(CARD).expect("card");
            let strip = cx.debug_bounds("status-stack-content");
            assert_eq!(
                strip.is_some(),
                height / zoom > 800.0,
                "{what}: folded away"
            );
            let bar = cx.debug_bounds("portal-composer").expect("composer");
            assert!(card.top() >= px(0.0), "{what}: {card:?}");
            let below = strip.map_or(bar.top(), |strip| strip.top());
            let stack = cx.debug_bounds("device-consent-stack").expect("stack");
            assert!(stack.bottom() <= below, "{what}: {stack:?} {below:?}");
            assert!(
                card.bottom() <= stack.bottom(),
                "{what}: {card:?} {stack:?}"
            );
            for button in ["device-consent-allow", "device-consent-deny"] {
                let button = cx.debug_bounds(button).expect(button);
                assert!(
                    button.bottom() <= card.bottom(),
                    "{what}: {button:?} {card:?}"
                );
            }
            assert!(bar.bottom() <= gpui::px(height), "{what}: {bar:?}");
            assert!(
                admits(win, cx, 1, false),
                "{what}: nothing moves or covers it"
            );
        }
    }
    wings_ui::scale::set_interface_scale(1.0);
}

/// A caret that blinks draws the window again but not the chat. The card is drawn all the same, so
/// Allow goes on counting.
#[gpui::test]
fn allow_stays_good_while_only_the_message_box_is_drawn_again(cx: &mut TestAppContext) {
    let (win, mut cx, _rx) = open(cx);
    let cx = &mut cx;
    show_tab(win, cx, 0);
    set(cx, vec![ask(1, "s1")]);
    settle(cx);
    settle(cx);
    assert!(admits(win, cx, 1, false));
    let chats = wings_ui::work::so_far().chat_builds;
    for blink in 0..4 {
        let input = win.read_with(cx, |ws, _| ws.composer_input.clone());
        input.unwrap().update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        assert!(admits(win, cx, 1, false), "blink {blink}");
    }
    let drawn = wings_ui::work::so_far().chat_builds - chats;
    assert_eq!(drawn, 0, "the chat kept its last drawing");
}

/// Menus and dialogs of the status strip lie over the card, so a click that closes one never
/// says yes.
#[gpui::test]
fn a_menu_or_dialog_of_the_status_strip_stops_allow(cx: &mut TestAppContext) {
    use wings_composer::model::{ControlConfirm, StatusAction, StatusMenu, StatusMenuKind};
    let (win, mut cx, _rx) = open(cx);
    let cx = &mut cx;
    let goal = serde_json::json!({
        "title": "Ship", "status": "active", "turns_used": 1, "max_turns": 4,
        "created_at": 5.0, "updated_at": 9e9, "subgoals": [],
    });
    cx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            let stack = &mut g.0.tabs[0].chat.status_stack;
            stack.apply_control_snapshot(&serde_json::json!({"control": {"goal": goal}}));
        });
    });
    show_tab(win, cx, 0);
    set(cx, vec![ask(1, "s1")]);
    win.update(cx, |ws, _, cx| ws.project_client_now(cx))
        .unwrap();
    settle(cx);
    settle(cx);
    assert!(admits(win, cx, 1, false));
    let menu = StatusMenu {
        kind: StatusMenuKind::Git,
        at: None,
    };
    for action in [
        StatusAction::OpenMenu(menu),
        StatusAction::Confirm(ControlConfirm::ClearGoal),
    ] {
        win.update(cx, |ws, window, cx| {
            crate::status_card::handle(ws, action.clone(), Some(window), cx);
        })
        .unwrap();
        settle(cx);
        settle(cx);
        assert!(!admits(win, cx, 1, false), "{action:?}");
        win.update(cx, |ws, _, cx| {
            ws.workspace.composer.status_ui.menu = None;
            ws.status_card.dialogs.clear();
            cx.notify();
        })
        .unwrap();
        settle(cx);
        settle(cx);
        assert!(admits(win, cx, 1, false), "closed again");
    }
}

/// A click that closes the Restore question, or the dialog of an address that did not open, never
/// says yes.
#[gpui::test]
fn the_restore_and_address_dialogs_stop_allow(cx: &mut TestAppContext) {
    use wings_transcript::model::TranscriptAction;
    let (win, mut cx, _rx) = open(cx);
    let cx = &mut cx;
    show_tab(win, cx, 0);
    set(cx, vec![ask(1, "s1")]);
    settle(cx);
    settle(cx);
    assert!(admits(win, cx, 1, false));
    win.update(cx, |ws, _, cx| {
        let ask = TranscriptAction::RestorePrompt("row-1".into());
        assert!(crate::prompt_glue::handle(ws, &ask, None, cx));
    })
    .unwrap();
    settle(cx);
    settle(cx);
    assert!(!admits(win, cx, 1, false), "restore");
    win.update(cx, |ws, window, cx| {
        ws.prompts.forget_question();
        crate::open_failed::show(ws, "mailto:x", false, cx);
        window.refresh();
    })
    .unwrap();
    settle(cx);
    settle(cx);
    assert!(!admits(win, cx, 1, false), "address");
    win.update(cx, |ws, window, cx| {
        crate::open_failed::close(ws, window, cx)
    })
    .unwrap();
    settle(cx);
    settle(cx);
    assert!(admits(win, cx, 1, false), "closed again");
}

/// In a narrow window side panels slide over the chat, but never over the card.
#[gpui::test]
fn a_side_panel_of_a_narrow_window_never_covers_the_card(cx: &mut TestAppContext) {
    use wings_shell::model::ShellAction;
    use wings_shell::narrow::Side;
    let (win, mut cx, _rx) = open(cx);
    let cx = &mut cx;
    show_tab(win, cx, 0);
    cx.simulate_resize(gpui::size(px(900.0), px(700.0)));
    settle(cx);
    let act = |cx: &mut VisualTestContext, action: ShellAction| {
        win.update(cx, |ws, w, cx| ws.handle_shell_action(action, w, cx))
            .unwrap();
        settle(cx);
        settle(cx);
    };
    act(cx, ShellAction::TouchEdge(Side::Left));
    assert!(cx.debug_bounds("side-sheet").is_some());
    set(cx, vec![ask(1, "s1")]);
    settle(cx);
    assert!(cx.debug_bounds("side-sheet").is_none(), "it makes way");
    act(cx, ShellAction::TouchEdge(Side::Left));
    assert!(cx.debug_bounds("side-sheet").is_none(), "and stays away");
    for side in [ShellAction::ToggleSidebar, ShellAction::ToggleOverview] {
        act(cx, side.clone());
        let card = cx.debug_bounds(CARD).expect("card");
        assert!(cx.debug_bounds("side-sheet").is_none(), "{side:?}");
        let chat = cx.debug_bounds("portal-center-slot").expect("chat");
        assert!(
            card.left() >= chat.left() && card.right() <= chat.right(),
            "{side:?}"
        );
        assert!(admits(win, cx, 1, false), "{side:?}");
        act(cx, side);
    }
}
