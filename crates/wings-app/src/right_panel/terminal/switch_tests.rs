//! Mounted terminal input through the workspace capture and bubble paths.

use gpui::{
    Entity, EntityInputHandler, KeyUpEvent, Keystroke, TestAppContext, VisualTestContext,
    WindowHandle, point,
};
use serde_json::json;
use wings_shell::model::TabItem;

use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::right_panel::{self, Tool, terminal};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

struct Rig {
    win: WindowHandle<WingsWorkspace>,
    view: VisualTestContext,
    pane: Entity<Pane>,
}

fn setup(cx: &mut TestAppContext) {
    install_test_guards();
    cx.update(|cx| {
        crate::globals::register_globals(cx, RuntimeOptions::default(), None);
        crate::bootstrap::install_app_menus(cx);
    });
}

impl Rig {
    fn open(cx: &mut TestAppContext, chats: usize, tabs: usize) -> Self {
        let sessions: Vec<_> = [("red", 3), ("blue", 2), ("green", 1)]
            .into_iter()
            .take(chats)
            .map(|(id, at)| json!({"id":id,"title":id,"profile":"default","source":"desktop","started_at":at}))
            .collect();
        let raw = json!({"agents":[{"name":"default","is_default":true}],"sessions":sessions});
        let win = cx.add_window(|_, cx| {
            let loaded = LoadedWorkspace::from_value(&raw).expect("fixture");
            WingsWorkspace::from_loaded(
                loaded,
                ConnectionMode::Fixture,
                RuntimeOptions::default(),
                cx,
            )
        });
        let mut view = VisualTestContext::from_window(win.into(), cx);
        let pane = win
            .update(&mut view, |ws, w, cx| {
                w.resize(size(px(1600.0), px(900.0)));
                w.activate_window();
                ws.workspace.composer.focused = false;
                ws.workspace.select_session(Some("red"), None);
                ws.shell.tabs = ["red", "blue", "green"]
                    .into_iter()
                    .take(tabs)
                    .map(|id| TabItem::new(id, id))
                    .collect();
                ws.shell.tabs[0].active = true;
                // No launch or Link: open writes go only to this pane's in-memory sink.
                let id = terminal::add_tab(
                    ws,
                    terminal::Source::Shell("fixture".into()),
                    ("red".into(), "default".into()),
                    None,
                    None,
                    w,
                    cx,
                );
                let state = &mut right_panel::state(ws).terminal;
                state.bring_forward(id);
                let pane = state.front().expect("pane").clone();
                pane.update(cx, |pane, _| pane.status = Status::Open);
                right_panel::open(ws, Tool::Terminal, w, cx);
                pane
            })
            .expect("window");
        view.run_until_parked();
        // The test platform never reports window hover. Click the chat to establish
        // the target zone, then return keyboard focus without clicking the panel.
        let panel = view.debug_bounds("tool-panel").expect("panel");
        let chat = point(panel.left() - px(80.0), panel.center().y);
        view.simulate_mouse_move(chat, None, Modifiers::none());
        view.simulate_mouse_down(chat, MouseButton::Left, Modifiers::none());
        view.simulate_mouse_up(chat, MouseButton::Left, Modifiers::none());
        win.update(&mut view, |ws, w, cx| {
            assert!(!ws.browser_pane.tools.zones.is_right_last());
            terminal::focus_front(ws, w, cx);
        })
        .expect("focus");
        view.run_until_parked();
        win.update(&mut view, |ws, w, cx| {
            assert!(terminal::has_focus(ws, w, cx));
            assert!(pane.read(cx).focus.is_rendered(w));
        })
        .expect("mounted");
        Self { win, view, pane }
    }

    fn press(&mut self, spec: &'static str) {
        let keystroke = Keystroke::parse(spec).expect("key");
        self.view
            .dispatch_keystroke(self.win.into(), keystroke.clone());
        self.view.simulate_event(KeyUpEvent { keystroke });
        self.view.simulate_modifiers_change(Modifiers::none());
        self.view.run_until_parked();
    }

    fn check(&mut self, chat: &str, bytes: &[u8]) {
        self.win
            .update(&mut self.view, |ws, _, cx| {
                let tab = ws.shell.active_tab().expect("active tab").id.as_str();
                let writes = &self.pane.read(cx).recorded_input;
                if bytes.is_empty() {
                    assert!(writes.is_empty(), "unexpected terminal writes: {writes:?}");
                }
                assert_eq!(
                    (
                        tab,
                        ws.workspace.active_session_id.as_deref(),
                        writes.concat().as_slice()
                    ),
                    (chat, Some(chat), bytes)
                );
            })
            .expect("window");
    }
}

#[gpui::test]
fn previous_wraps_once_in_the_dispatch_window(cx: &mut TestAppContext) {
    setup(cx);
    let mut here = Rig::open(cx, 3, 3);
    let mut other = Rig::open(cx, 3, 3);
    assert_eq!(cx.read(|cx| cx.active_window()), Some(other.win.into()));
    here.press("ctrl-shift-tab");
    here.check("green", &[]);
    other.check("red", &[]);
}

#[gpui::test]
fn control_digit_switches_instead_of_sending_escape(cx: &mut TestAppContext) {
    setup(cx);
    let mut rig = Rig::open(cx, 3, 3);
    // Keep the third visible session distinct from the third tab. Literal Control
    // is a session slot on macOS, a tab slot ahead of the profile alias elsewhere.
    rig.win
        .update(&mut rig.view, |ws, _, cx| {
            assert_eq!(
                crate::workspace_keys_extra::session_order(&ws.workspace.sidebar),
                ["red", "blue", "green"]
            );
            ws.shell.tabs.swap(1, 2);
            cx.notify();
        })
        .expect("tab order");
    rig.view.run_until_parked();
    rig.press("ctrl-3");
    rig.check(
        if cfg!(target_os = "macos") {
            "green"
        } else {
            "blue"
        },
        &[],
    );
}

#[gpui::test]
fn a_marked_terminal_owns_its_composition(cx: &mut TestAppContext) {
    setup(cx);
    let mut rig = Rig::open(cx, 3, 3);
    rig.view.update(|w, cx| {
        rig.pane.update(cx, |p, cx| {
            p.replace_and_mark_text_in_range(None, "ni", None, w, cx)
        })
    });
    rig.press("ctrl-shift-tab");
    rig.check("red", &[]);
    rig.view.simulate_input("你");
    rig.check("red", "你".as_bytes());
}

#[gpui::test]
fn the_same_key_uses_recent_chats_only_when_available(cx: &mut TestAppContext) {
    setup(cx);
    let mut empty = Rig::open(cx, 1, 1);
    empty.press("ctrl-shift-tab");
    empty.press("ctrl-3");
    empty.check("red", b"\x1b[Z\x1b");
    cx.update(|cx| crate::keymap_glue::set_stored(Some(r#"{"session.slot.9":["ctrl+u"]}"#), cx));
    empty.press("ctrl-u");
    empty.check("red", b"\x1b[Z\x1b\x15");
    let mut recent = Rig::open(cx, 3, 1);
    recent.press("ctrl-shift-tab");
    recent.check("green", &[]);
}

#[gpui::test]
fn only_the_effective_binding_can_take_a_terminal_key(cx: &mut TestAppContext) {
    setup(cx);
    let mut rig = Rig::open(cx, 3, 3);
    let clear = r#"{"session.prev":[],"view.tabSlot.3":[],"session.slot.3":[]}"#;
    cx.update(|cx| crate::keymap_glue::set_stored(Some(clear), cx));
    rig.press("ctrl-shift-tab");
    rig.press("ctrl-3");
    rig.check("red", b"\x1b[Z\x1b");
    let remap = r#"{"session.prev":["ctrl+u"],"composer.modelPicker":["ctrl+u"]}"#;
    cx.update(|cx| crate::keymap_glue::set_stored(Some(remap), cx));
    rig.press("ctrl-u");
    rig.check("red", b"\x1b[Z\x1b\x15");
    cx.update(|cx| crate::keymap_glue::set_stored(Some(r#"{"session.prev":["ctrl+u"]}"#), cx));
    rig.press("ctrl-shift-tab");
    rig.press("ctrl-u");
    rig.check("green", b"\x1b[Z\x1b\x15\x1b[Z");
}

#[gpui::test]
fn declined_tab_can_fall_through_to_a_bound_session_slot(cx: &mut TestAppContext) {
    setup(cx);
    let mut rig = Rig::open(cx, 3, 2);
    let map = r#"{"view.tabSlot.3":["ctrl+u"],"session.slot.2":["ctrl+u"]}"#;
    cx.update(|cx| crate::keymap_glue::set_stored(Some(map), cx));
    rig.press("ctrl-u");
    rig.check("blue", &[]);
}

#[gpui::test]
fn other_switch_chords_still_step_once(cx: &mut TestAppContext) {
    setup(cx);
    let mut forward = Rig::open(cx, 3, 3);
    forward.press("ctrl-tab");
    forward.check("blue", &[]);
    let mut rebound = Rig::open(cx, 3, 3);
    cx.update(|cx| {
        crate::keymap_glue::set_stored(Some(r#"{"session.prev":["ctrl+shift+u"]}"#), cx)
    });
    rebound.press("ctrl-shift-u");
    rebound.check("green", &[]);
}

#[gpui::test]
fn ordinary_input_stays_in_the_focused_pane(cx: &mut TestAppContext) {
    setup(cx);
    let mut other = Rig::open(cx, 3, 3);
    let mut rig = Rig::open(cx, 3, 3);
    for spec in ["ctrl-w", "shift-tab", "ctrl-c", "ctrl-d", "ctrl-r", "x"] {
        rig.press(spec);
    }
    rig.view.simulate_input("ø");
    let bytes = "\x17\x1b[Z\x03\x04\x12xø".as_bytes();
    rig.check("red", bytes);
    rig.win
        .update(&mut rig.view, |ws, w, cx| w.focus(&ws.focus.clone(), cx))
        .expect("blur");
    rig.view.run_until_parked();
    rig.press("ctrl-tab");
    rig.check("blue", bytes);
    other.check("red", &[]);
}

struct MacPaneHost {
    pane: Entity<Pane>,
    bubbled: std::rc::Rc<std::cell::RefCell<Vec<String>>>,
}

impl Render for MacPaneHost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pane = self.pane.clone();
        let focus = pane.read(cx).focus.clone();
        let bubbled = self.bubbled.clone();
        div()
            .size_full()
            .on_key_down(move |e: &KeyDownEvent, _, _| {
                bubbled.borrow_mut().push(e.keystroke.key.clone());
            })
            .child(div().size_full().track_focus(&focus).on_key_down(
                move |e: &KeyDownEvent, _, cx| {
                    pane.update(cx, |p, cx| keys::handle_pane_key(p, e, true, cx));
                },
            ))
    }
}

#[gpui::test]
fn menukeys_p09_macos_cmd_w_bubbles_unless_open_and_cmd_r_stays_swallowed(cx: &mut TestAppContext) {
    use gpui::AppContext as _;
    setup(cx);
    let bubbled = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    let bubbled_host = bubbled.clone();
    let mut pane_slot = None;
    let win = cx.add_window(|w, cx| {
        let pane = cx.new(|cx| Pane::new(None, String::new(), wings_ui::Theme::dark(), w, cx));
        pane_slot = Some(pane.clone());
        MacPaneHost {
            pane,
            bubbled: bubbled_host,
        }
    });
    let pane = pane_slot.expect("pane");
    let mut view = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut view, |host, w, cx| {
        w.activate_window();
        let focus = host.pane.read(cx).focus.clone();
        w.focus(&focus, cx);
    })
    .expect("focus");
    view.run_until_parked();

    let send = |view: &mut VisualTestContext, spec: &'static str| {
        let ks = Keystroke::parse(spec).expect("ks");
        view.dispatch_keystroke(win.into(), ks);
        view.run_until_parked();
    };

    // Live interactive shell: Cmd+W writes ^W (0x17) and Cmd+R writes ^R (0x12); neither bubbles.
    pane.update(&mut view, |p, _| {
        p.status = Status::Open;
        p.recorded_input.clear();
    });
    bubbled.borrow_mut().clear();
    send(&mut view, "cmd-w");
    send(&mut view, "cmd-r");
    let sent = pane.read_with(&view, |p, _| p.recorded_input.clone());
    assert_eq!(sent, vec![vec![0x17], vec![0x12]]);
    assert!(bubbled.borrow().is_empty(), "open shell must consume both");

    // Non-live / read-only terminals: Cmd+W bubbles so close-tab closes the tab,
    // while Cmd+R stays swallowed (matches Desktop terminal-context-menu.ts:18-29, 75-86).
    for status in [
        Status::ReadOnly,
        Status::Closed { retry: false },
        Status::Closed { retry: true },
        Status::Starting,
        Status::Reconnecting,
    ] {
        pane.update(&mut view, |p, cx| {
            p.status = status;
            p.recorded_input.clear();
            p.vt.feed(b"hello");
            p.select_all(cx);
        });
        bubbled.borrow_mut().clear();
        send(&mut view, "cmd-w");
        assert_eq!(
            bubbled.borrow().as_slice(),
            &["w"],
            "Cmd+W must bubble for {status:?}"
        );
        pane.read_with(&view, |p, _| {
            assert!(p.recorded_input.is_empty(), "{status:?}");
            assert!(
                p.selection.is_some(),
                "bubbled Cmd+W must not clear selection for {status:?}"
            );
        });

        bubbled.borrow_mut().clear();
        send(&mut view, "cmd-r");
        assert!(
            bubbled.borrow().is_empty(),
            "Cmd+R must stay swallowed for {status:?}"
        );
        pane.read_with(&view, |p, _| {
            assert!(p.recorded_input.is_empty(), "{status:?}");
        });
    }

    // End-to-end close routing: running view.closeTab while a focused terminal is ReadOnly
    // or Closed closes that terminal tab and leaves the chat tabs open.
    for status in [Status::ReadOnly, Status::Closed { retry: false }] {
        let mut rig = Rig::open(cx, 2, 2);
        rig.pane.update(&mut rig.view, |p, _| p.status = status);
        rig.win
            .update(&mut rig.view, |ws, w, cx| {
                assert_eq!(right_panel::state(ws).terminal.tabs.len(), 1);
                assert!(terminal::has_focus(ws, w, cx));
                crate::keymap_run::run_menu(ws, "view.closeTab", w, cx);
                assert!(
                    right_panel::state(ws).terminal.tabs.is_empty(),
                    "view.closeTab must close focused {status:?} terminal"
                );
                assert_eq!(ws.shell.tabs.len(), 2, "chat tabs remain open");
            })
            .expect("closeTab");
    }
}

#[gpui::test]
fn menukeys_p11_terminal_menus_keyboard_nav_and_isolation(cx: &mut TestAppContext) {
    use wings_sidebar::model::FleetMachineGroup;
    use wings_ui::menu_nav;
    setup(cx);
    let mut rig = Rig::open(cx, 2, 2);
    rig.win
        .update(&mut rig.view, |ws, _, cx| {
            ws.workspace.sidebar.fleet_groups.push(FleetMachineGroup {
                connection_id: "remote-box".into(),
                label: "Remote Box".into(),
                ..FleetMachineGroup::default()
            });
            cx.notify();
        })
        .expect("fleet");
    rig.view.run_until_parked();

    let key = |rig: &mut Rig, spec: &str| {
        let os = rig.view.update(|_, cx| cx.platform_info().os);
        rig.view.dispatch_keystroke(
            rig.win.into(),
            Keystroke::parse_with_os(spec, os).expect("ks"),
        );
        rig.view.run_until_parked();
    };
    let cur = |rig: &mut Rig, id: &'static str| {
        rig.view.update(|w, cx| menu_nav::active_cursor(id, w, cx))
    };
    let lbl = |rig: &mut Rig, id: &'static str| {
        rig.view.update(|w, cx| menu_nav::active_label(id, w, cx))
    };

    // 1. Terminal screen context menu: keys never leak to the focused terminal pane.
    rig.pane.update(&mut rig.view, |p, cx| {
        p.vt.feed(b"hello");
        p.recorded_input.clear();
        cx.notify();
    });
    let screen = rig
        .view
        .debug_bounds("terminal-screen")
        .expect("screen")
        .center();
    rig.view
        .simulate_mouse_down(screen, MouseButton::Right, Modifiers::none());
    rig.view
        .simulate_mouse_up(screen, MouseButton::Right, Modifiers::none());
    rig.view.run_until_parked();
    assert!(rig.view.debug_bounds("terminal-menu").is_some());

    key(&mut rig, "down");
    assert_eq!(cur(&mut rig, "terminal-screen-menu"), Some(0));
    key(&mut rig, "x");
    key(&mut rig, "end");
    assert_eq!(
        lbl(&mut rig, "terminal-screen-menu").as_deref(),
        Some(s::CONTEXT_MENU_EDIT_SELECT_ALL)
    );
    assert!(
        rig.pane
            .read_with(&rig.view, |p, _| p.recorded_input.is_empty()),
        "keys while terminal screen menu is open must not reach PTY"
    );
    key(&mut rig, "space");
    rig.win
        .update(&mut rig.view, |ws, _, cx| {
            assert!(!right_panel::state(ws).terminal.has_menu());
            assert!(rig.pane.read(cx).has_selection(), "Select All activated");
            assert!(rig.pane.read(cx).recorded_input.is_empty());
        })
        .expect("select all");

    // Reopen screen menu and press Escape -> closes menu and restores terminal focus.
    rig.win
        .update(&mut rig.view, terminal::focus_front)
        .expect("refocus");
    rig.view.run_until_parked();
    rig.view
        .simulate_mouse_down(screen, MouseButton::Right, Modifiers::none());
    rig.view
        .simulate_mouse_up(screen, MouseButton::Right, Modifiers::none());
    rig.view.run_until_parked();
    key(&mut rig, "escape");
    rig.win
        .update(&mut rig.view, |ws, w, cx| {
            assert!(!right_panel::state(ws).terminal.has_menu());
            assert!(
                terminal::has_focus(ws, w, cx),
                "Escape restores terminal focus"
            );
        })
        .expect("restored");

    // 2. Terminal tab context menu: Up/Down/Home/End/Escape.
    let tab = rig
        .view
        .debug_bounds("terminal-tab-0")
        .expect("tab")
        .center();
    rig.view
        .simulate_mouse_down(tab, MouseButton::Right, Modifiers::none());
    rig.view
        .simulate_mouse_up(tab, MouseButton::Right, Modifiers::none());
    rig.view.run_until_parked();
    key(&mut rig, "down");
    assert_eq!(
        lbl(&mut rig, "terminal-tab-menu").as_deref(),
        Some(s::FILE_MENU_RENAME)
    );
    key(&mut rig, "end");
    assert_eq!(
        lbl(&mut rig, "terminal-tab-menu").as_deref(),
        Some(s::RIGHT_SIDEBAR_TERMINAL_HIDE)
    );
    key(&mut rig, "home");
    assert_eq!(cur(&mut rig, "terminal-tab-menu"), Some(0));
    key(&mut rig, "up");
    assert_eq!(
        lbl(&mut rig, "terminal-tab-menu").as_deref(),
        Some(s::RIGHT_SIDEBAR_TERMINAL_HIDE)
    );
    key(&mut rig, "escape");
    assert!(
        !rig.win
            .read_with(&rig.view, |ws, _| ws.browser_pane.tools.terminal.has_menu())
            .unwrap()
    );

    // 3. Terminal machine menu: click chevron, Down/End/typeahead, Escape.
    let more = rig
        .view
        .debug_bounds("terminal-new-on")
        .expect("new-on")
        .center();
    rig.view.simulate_click(more, Modifiers::none());
    rig.view.run_until_parked();
    assert!(rig.view.debug_bounds("terminal-menu").is_some());
    key(&mut rig, "down");
    assert_eq!(cur(&mut rig, "terminal-machine-menu"), Some(0));
    key(&mut rig, "r");
    assert_eq!(
        lbl(&mut rig, "terminal-machine-menu").as_deref(),
        Some("Remote Box")
    );
    key(&mut rig, "escape");
    assert!(
        !rig.win
            .read_with(&rig.view, |ws, _| ws.browser_pane.tools.terminal.has_menu())
            .unwrap()
    );
}
