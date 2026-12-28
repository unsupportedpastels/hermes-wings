//! Exercise the mounted chat, including both halves of a press across redraws.
use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::{RuntimeOptions, install_test_guards};
use gpui::{
    Keystroke, Modifiers, MouseButton, TestAppContext, VisualTestContext, WindowHandle, point, px,
    size,
};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Event};
use wings_shell::narrow::Side;

const OPEN: &str = "portal-overview-toggle";
const SHEET: &str = "side-sheet";
const RUN: &str = "approval-run";

fn ask(c: &mut Client, text: &str) {
    let data = json!({"command": text, "choices": ["once", "session", "always", "deny"]});
    c.tabs[0].chat.ask(json!("same"), None, true, data);
}

fn setup(cx: &mut TestAppContext, pending: bool) -> UnboundedReceiver<Command> {
    install_test_guards();
    let (tx, rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    let mut tab = Tab::new(77);
    (tab.chat.id, tab.chat.stored) = ("s1".into(), "s1".into());
    tab.chat.push("user", "go".into());
    tab.chat.push("assistant", "working".into());
    (c.tabs, c.selected) = (vec![tab], 0);
    if pending {
        ask(&mut c, "first");
    }
    cx.update(|cx| {
        crate::globals::register_globals(cx, RuntimeOptions::default(), None);
        crate::bootstrap::install_app_menus(cx);
        cx.set_global(Pcg(c));
    });
    rx
}

struct Chat(WindowHandle<Ws>, VisualTestContext);
impl Chat {
    fn mount(cx: &mut TestAppContext, rx: &mut UnboundedReceiver<Command>) -> Self {
        let win = cx.open_window(size(px(560.), px(820.)), |_, cx| {
            Ws::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Connected,
                RuntimeOptions::default(),
                cx,
            )
        });
        let mut chat = Self(win, VisualTestContext::from_window(win.into(), cx));
        chat.1.simulate_accessibility_activation();
        chat.with(|ws, w, cx| {
            w.activate_window();
            ws.project_client_now(cx);
            w.focus(&ws.focus, cx);
            cx.notify();
        });
        // Initial projection reads control state once, shared between windows.
        while let Ok(command) = rx.try_recv() {
            assert!(
                matches!(command, Command::Rpc {method, ..} if method == "session.control.read")
            );
        }
        chat
    }
    fn with<R>(&mut self, f: impl FnOnce(&mut Ws, &mut Window, &mut C<'_>) -> R) -> R {
        let result = self.0.update(&mut self.1, f).unwrap();
        self.1.run_until_parked();
        result
    }
    fn change(&mut self, f: impl FnOnce(&mut Client)) {
        self.with(|ws, _, cx| {
            cx.update_global::<Pcg, _>(|g, _| f(&mut g.0));
            ws.project_client_now(cx);
            cx.notify();
        });
    }
    fn click(&mut self, id: &'static str) {
        let at = self.1.debug_bounds(id).expect(id).center();
        self.1.simulate_click(at, Modifiers::none());
        self.1.run_until_parked();
    }
    fn down(&mut self, key: &'static str, is_held: bool) {
        let keystroke = self
            .1
            .update(|_, cx| Keystroke::parse_with_os(key, cx.platform_info().os).unwrap());
        self.1.simulate_event(KeyDownEvent {
            keystroke,
            is_held,
            prefer_character_input: false,
        });
        self.1.run_until_parked();
    }
    fn up(&mut self, key: &'static str) {
        let keystroke = self
            .1
            .update(|_, cx| Keystroke::parse_with_os(key, cx.platform_info().os).unwrap());
        self.1.simulate_event(KeyUpEvent { keystroke });
        self.1.run_until_parked();
    }
    fn press(&mut self, key: &'static str) {
        self.down(key, false);
        self.up(key);
    }
    fn focus_id(&mut self) -> String {
        let raw = self.1.update(|w, _| w.debug_a11y_tree_json()).unwrap();
        let tree: Value = serde_json::from_str(&raw).unwrap();
        tree["nodes"][tree["gpui_focus"].as_str().unwrap()]["element_id"].to_string()
    }
    fn opened(&mut self) -> FocusHandle {
        assert!(
            self.1.debug_bounds(SHEET).is_some(),
            "Overview did not open"
        );
        assert!(self.1.debug_bounds("sheet-scrim").is_some());
        assert!(self.focus_id().contains(SHEET));
        self.1.update(|w, cx| w.focused(cx).unwrap())
    }
    fn pending(&mut self, text: &str) {
        assert!(self.1.debug_bounds(SHEET).is_none());
        assert!(self.1.debug_bounds(RUN).is_some());
        self.with(|ws, w, cx| {
            let card = front(ws).expect("visible approval");
            assert_eq!(card.details(), text);
            assert!(!card.waiting && ws.workspace.transcript.approval_ui.sent.is_none());
            assert!(ws.live.approval_decisions.contains_key(&card.id));
            assert!(w.focused(cx).unwrap().is_rendered(w));
        });
    }
}

fn quiet(rx: &UnboundedReceiver<Command>) {
    assert_eq!(rx.len(), 0, "unexpected commands or writes");
}
fn once(rx: &mut UnboundedReceiver<Command>) {
    assert_eq!(rx.len(), 1);
    let Command::Reply { id, result } = rx.try_recv().unwrap() else {
        panic!("expected a reply")
    };
    assert_eq!(id, "same");
    assert_eq!(result.unwrap()["choice"], "once");
}

#[gpui::test]
fn drawer_contains_tab_shortcuts_and_enter_in_its_own_window(cx: &mut TestAppContext) {
    let mut rx = setup(cx, true);
    let mut a = Chat::mount(cx, &mut rx);
    let mut b = Chat::mount(cx, &mut rx);
    a.pending("first");
    b.pending("first");
    quiet(&rx);
    b.click(OPEN);
    let pane = b.opened();
    for key in [
        "enter",
        "secondary-enter",
        "secondary-l",
        "/",
        "secondary-f",
        "space",
    ] {
        b.press(key);
        b.with(|_, w, cx| assert!(pane.contains_focused(w, cx), "{key} escaped"));
        quiet(&rx);
    }
    for key in ["tab", "shift-tab"] {
        for _ in 0..20 {
            b.press(key);
            b.with(|_, w, cx| assert!(pane.contains_focused(w, cx), "{key} escaped"));
        }
    }
    b.down("escape", false);
    b.down("escape", true);
    b.up("escape");
    b.pending("first");
    assert!(b.focus_id().contains(OPEN));
    b.press("enter");
    b.opened();
    a.pending("first");
    quiet(&rx);
    a.press("enter");
    once(&mut rx);
    b.opened();
}

#[gpui::test]
fn shortcut_from_a_draft_and_backdrop_or_resize_retire_the_sheet(cx: &mut TestAppContext) {
    let mut rx = setup(cx, true);
    let mut chat = Chat::mount(cx, &mut rx);
    chat.with(|ws, w, cx| ws.focus_composer(w, cx));
    chat.1.simulate_input("unsent");
    chat.press("secondary-j");
    chat.opened();
    chat.press("enter");
    chat.press("escape");
    chat.pending("first");
    chat.with(|ws, w, cx| {
        assert!(ws.composer_input.focus_handle(cx).is_focused(w));
        assert_eq!(ws.composer_input.read(cx).text(), "unsent");
    });
    chat.click(OPEN);
    chat.opened();
    chat.1
        .simulate_click(point(px(62.), px(760.)), Modifiers::none());
    chat.pending("first");
    chat.with(|ws, w, _| assert!(ws.focus.is_focused(w)));
    chat.click(OPEN);
    let pane = chat.opened();
    chat.1.simulate_resize(size(px(1280.), px(820.)));
    chat.1.run_until_parked();
    chat.pending("first");
    chat.with(|ws, w, cx| {
        assert!(!pane.is_rendered(w));
        assert_eq!(ws.composer_input.read(cx).text(), "unsent");
    });
    quiet(&rx);
}

#[gpui::test]
fn release_on_the_last_chat_frame_is_not_an_answer(cx: &mut TestAppContext) {
    let mut rx = setup(cx, true);
    let mut chat = Chat::mount(cx, &mut rx);
    let at = chat.1.debug_bounds(RUN).unwrap().center();
    chat.1
        .simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    let root = chat.0.entity(&chat.1).unwrap();
    chat.1.update(|w, cx| {
        root.update(cx, |ws, cx| {
            ws.handle_shell_action(wings_shell::model::ShellAction::ToggleOverview, w, cx)
        });
        w.dispatch_event(
            gpui::PlatformInput::MouseUp(gpui::MouseUpEvent {
                position: at,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
                click_count: 1,
            }),
            cx,
        );
    });
    chat.1.run_until_parked();
    chat.opened();
    quiet(&rx);
    chat.press("escape");
    chat.pending("first");
    chat.click(RUN);
    once(&mut rx);
}

#[gpui::test]
fn held_press_across_a_drawer_or_replaced_request_is_not_a_click(cx: &mut TestAppContext) {
    let mut rx = setup(cx, true);
    let mut chat = Chat::mount(cx, &mut rx);
    for replacement in [false, true] {
        let at = chat.1.debug_bounds(RUN).unwrap().center();
        chat.1
            .simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
        chat.press("secondary-j");
        chat.opened();
        if replacement {
            chat.change(|c| ask(c, "other"));
        } else {
            chat.press("escape");
        }
        chat.1
            .simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
        chat.pending(if replacement { "other" } else { "first" });
        quiet(&rx);
    }
    chat.click(RUN);
    once(&mut rx);
}

#[gpui::test]
fn returning_to_a_button_cannot_complete_a_key_started_under_the_sheet(cx: &mut TestAppContext) {
    let mut rx = setup(cx, true);
    let mut chat = Chat::mount(cx, &mut rx);
    for _ in 0..40 {
        chat.press("tab");
        if chat.focus_id().contains("approval-ok-") {
            break;
        }
    }
    assert!(chat.focus_id().contains("approval-ok-"));
    chat.down("space", false);
    chat.press("secondary-j");
    chat.opened();
    chat.press("escape");
    assert!(chat.focus_id().contains("approval-ok-"));
    chat.down("space", true);
    chat.up("space");
    quiet(&rx);
    chat.pending("first");
    chat.press("space");
    once(&mut rx);
}

#[gpui::test]
fn a_retained_root_or_empty_editor_cannot_answer_before_the_next_draw(cx: &mut TestAppContext) {
    let mut rx = setup(cx, true);
    let mut chat = Chat::mount(cx, &mut rx);
    for editor in [false, true] {
        chat.click(OPEN);
        chat.opened();
        let target = chat.with(|ws, _, cx| {
            if editor {
                ws.composer_input.focus_handle(cx)
            } else {
                ws.focus.clone()
            }
        });
        chat.1.update(|w, cx| {
            w.focus(&target, cx);
            for key in ["enter", "escape"] {
                w.dispatch_event(
                    gpui::PlatformInput::KeyDown(KeyDownEvent {
                        keystroke: Keystroke::parse(key).unwrap(),
                        is_held: false,
                        prefer_character_input: false,
                    }),
                    cx,
                );
            }
        });
        chat.1.run_until_parked();
        quiet(&rx);
        chat.pending("first");
        assert!(chat.focus_id().contains(OPEN));
    }
}

#[gpui::test]
fn late_arrival_exposes_the_card_but_not_to_a_held_key(cx: &mut TestAppContext) {
    let mut rx = setup(cx, false);
    let mut chat = Chat::mount(cx, &mut rx);
    chat.click(OPEN);
    let pane = chat.opened();
    chat.press("secondary-l");
    chat.with(|_, w, cx| assert!(pane.contains_focused(w, cx)));
    chat.down("enter", false);
    chat.change(|c| ask(c, "late"));
    chat.down("enter", true);
    chat.up("enter");
    chat.pending("late");
    quiet(&rx);
    chat.click(RUN);
    once(&mut rx);
}

#[gpui::test]
fn a_question_or_a_tool_does_not_qualify_for_the_drawer(cx: &mut TestAppContext) {
    let mut rx = setup(cx, true);
    let mut chat = Chat::mount(cx, &mut rx);
    chat.with(|ws, _, cx| {
        ws.workspace.transcript.messages.last_mut().unwrap().clarify = Some(Default::default());
        cx.notify();
    });
    chat.click(OPEN);
    assert!(chat.1.debug_bounds(SHEET).is_none());
    chat.with(|ws, w, cx| {
        ws.workspace.transcript.messages.last_mut().unwrap().clarify = None;
        crate::right_panel::preview_draft(ws, "note.txt".into(), b"draft", w, cx);
    });
    chat.click(OPEN);
    chat.pending("first");
    quiet(&rx);
}

#[gpui::test]
fn an_automatic_reveal_or_another_prompt_never_gets_the_exception(cx: &mut TestAppContext) {
    let mut rx = setup(cx, true);
    let mut chat = Chat::mount(cx, &mut rx);
    chat.with(|ws, _, cx| {
        ws.shell.overview_open = false;
        cx.notify();
    });
    chat.with(|ws, _, cx| {
        ws.shell.overview_open = true;
        ws.shell.narrow.touch_edge(Side::Right);
        cx.notify();
    });
    chat.pending("first");
    assert!(chat.1.debug_bounds("edge-strip-right").is_none());
    chat.click("compact-nav-toggle");
    chat.pending("first");
    chat.click("approval-more");
    chat.click("approval-menu-always");
    chat.press("secondary-j");
    assert!(chat.1.debug_bounds("approval-always-dialog").is_some());
    assert!(chat.1.debug_bounds(SHEET).is_none());
    chat.press("escape");
    chat.pending("first");
    chat.change(|c| {
        c.event(Event::Request {
            id: json!("other"),
            method: "sudo".into(),
            params: json!({"session_id":"s1","command":"synthetic"}),
        })
    });
    chat.press("secondary-j");
    assert!(chat.1.debug_bounds("secret-prompt-confirm").is_some());
    assert!(chat.1.debug_bounds(SHEET).is_none());
    quiet(&rx);
}

#[path = "compact_chat_tests.rs"]
mod compact_chat;
