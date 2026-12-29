//! The actual mounted dock, including workspace key dispatch and tool owners.

#[path = "flip_edit_tests.rs"]
mod editing;

use super::*;
use crate::keymap_glue::set_stored;
use crate::workspace_actions::browser_pane::view::agent_preview::tests::{Rx, open_chats};
use gpui::{
    Bounds, EntityInputHandler, Focusable, Modifiers, MouseButton, Pixels, TestAppContext,
    VisualTestContext as View, WindowHandle, point, px, size,
};

const FLIP: &str = "secondary-\\";
const SIDE: &str = "portal-sidebar-slot";
const CHAT: &str = "portal-center-slot";
const TOOLS: &str = "portal-right-pane-slot";
const OVERVIEW: &str = "portal-overview-slot";
const SB: &str = "portal-sidebar-sash";
const OV: &str = "portal-overview-sash";
const TOOL: &str = "tool-panel-sash";
const RAIL: &str = "portal-nav-rail";

fn mounted(cx: &mut TestAppContext, tools: bool) -> (WindowHandle<Ws>, View, Rx) {
    let (win, mut v, mut rx) = open_chats(cx);
    cx.update(crate::bootstrap::install_app_menus);
    v.simulate_resize(size(px(1600.), px(900.)));
    win.update(&mut v, |ws, w, cx| {
        w.activate_window();
        ws.shell.rail_collapsed = true;
        ws.shell.sidebar_open = true;
        ws.shell.overview_open = true;
        ws.shell.set_sidebar_width(364.);
        ws.shell.set_overview_width(408.);
        if tools {
            open(ws, Tool::Files, w, cx);
            open(ws, Tool::Review, w, cx);
            resize(ws, Some(428.), cx);
        } else {
            ws.focus_composer(w, cx);
        }
        cx.notify();
    })
    .unwrap();
    v.run_until_parked();
    while rx.try_recv().is_ok() {}
    (win, v, rx)
}

fn rect(v: &mut View, name: &'static str) -> Bounds<Pixels> {
    v.debug_bounds(name).expect(name)
}
fn press(v: &mut View, key: &str) {
    v.simulate_keystrokes(key);
    v.run_until_parked();
}
fn click(v: &mut View, id: &'static str) {
    let p = rect(v, id).center();
    v.simulate_click(p, Modifiers::none());
    v.run_until_parked();
}
fn check(v: &mut View, flipped: bool, tools: bool, sw: f32, tw: f32) {
    let rail = rect(v, RAIL);
    let side = rect(v, SIDE);
    let chat = rect(v, CHAT);
    let panel = rect(v, if tools { TOOLS } else { OVERVIEW });
    let (left, right) = if flipped {
        (panel, side)
    } else {
        (side, panel)
    };
    assert_eq!((rail.left(), rail.right()), (px(0.), px(80.)));
    assert_eq!((side.size.width, panel.size.width), (px(sw), px(tw)));
    assert_eq!(
        (left.left(), left.right(), right.left(), right.right()),
        (px(81.), chat.left(), chat.right(), px(1593.))
    );
    if let Some(band) = v.debug_bounds("window-controls-band") {
        assert_eq!((band.left(), band.right()), (right.left(), right.right()));
    }
    let tool = if tools { TOOL } else { OV };
    let (first, second) = if flipped { (tool, SB) } else { (SB, tool) };
    for (name, x) in [(first, chat.left()), (second, right.left())] {
        let hit = rect(v, name);
        assert_eq!((hit.left(), hit.size.width), (x, px(8.)), "{name}");
    }
}

#[gpui::test]
fn mirror_twice_retains_focused_tool_tabs_and_header(cx: &mut TestAppContext) {
    let (win, mut v, rx) = mounted(cx, true);
    let owner = win
        .update(&mut v, |ws, _, cx| focus_handle(ws, cx))
        .unwrap();
    for (i, flipped) in [false, true, false].into_iter().enumerate() {
        check(&mut v, flipped, true, 364., 428.);
        win.update(&mut v, |ws, w, _| {
            assert!(owner.is_focused(w) && owner.is_rendered(w));
            assert_eq!(state(ws).tabs(), [Tool::Files, Tool::Review]);
            assert_eq!(state(ws).front(), Some(Tool::Review));
        })
        .unwrap();
        assert!(rx.is_empty());
        if flipped {
            click(&mut v, "tool-tab-files");
            assert!(v.debug_bounds("files-pane").is_some());
            press(&mut v, "ctrl-tab");
            assert_eq!(
                win.update(&mut v, |ws, _, _| state(ws).front()).unwrap(),
                Some(Tool::Review)
            );
        }
        if i < 2 {
            press(&mut v, FLIP);
        }
    }
}

#[gpui::test]
fn remap_and_clear_while_writing_do_not_dispatch_or_steal_focus(cx: &mut TestAppContext) {
    let (win, mut v, rx) = mounted(cx, false);
    let key = "secondary-alt-u";
    v.simulate_input("draft");
    cx.update(|cx| set_stored(Some(r#"{"view.flipPanes":["mod+alt+u"]}"#), cx));
    press(&mut v, FLIP);
    check(&mut v, false, false, 364., 408.);
    press(&mut v, key);
    check(&mut v, true, false, 364., 408.);
    win.update(&mut v, |ws, w, cx| {
        assert!(ws.composer_input.focus_handle(cx).is_focused(w));
        ws.composer_input.update(cx, |i, cx| {
            assert_eq!(i.text(), "draft");
            i.replace_and_mark_text_in_range(None, "ni", None, w, cx);
        });
    })
    .unwrap();
    press(&mut v, key);
    check(&mut v, true, false, 364., 408.);
    win.update(&mut v, |ws, w, cx| {
        ws.composer_input.update(cx, |i, cx| {
            assert!(i.marked_range().is_some());
            i.replace_text_in_range(None, "", w, cx);
        })
    })
    .unwrap();
    cx.update(|cx| set_stored(Some(r#"{"view.flipPanes":[]}"#), cx));
    press(&mut v, key);
    press(&mut v, FLIP);
    check(&mut v, true, false, 364., 408.);
    assert!(rx.is_empty());
}

fn drag(v: &mut View, name: &'static str, dx: f32) {
    let p = rect(v, name).center();
    let end = point(p.x + px(dx), p.y);
    v.simulate_mouse_down(p, MouseButton::Left, Modifiers::none());
    v.simulate_mouse_move(end, MouseButton::Left, Modifiers::none());
    v.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
    v.run_until_parked();
}

#[gpui::test]
fn resize_follows_the_seam_not_the_original_edge(cx: &mut TestAppContext) {
    let (_, mut v, rx) = mounted(cx, true);
    press(&mut v, FLIP);
    drag(&mut v, SB, 16.);
    drag(&mut v, TOOL, 32.);
    check(&mut v, true, true, 348., 460.);
    press(&mut v, FLIP);
    check(&mut v, false, true, 348., 460.);
    drag(&mut v, SB, 16.);
    drag(&mut v, TOOL, 32.);
    check(&mut v, false, true, 364., 428.);
    assert!(rx.is_empty());
}
fn double(v: &mut View, name: &'static str) {
    let position = rect(v, name).center();
    v.simulate_event(gpui::MouseDownEvent {
        position,
        button: MouseButton::Left,
        click_count: 2,
        first_mouse: false,
        modifiers: Modifiers::none(),
    });
    v.simulate_mouse_up(position, MouseButton::Left, Modifiers::none());
    v.run_until_parked();
}

#[gpui::test]
fn moving_the_dock_retires_old_drags_and_reset_follows_each_owner(cx: &mut TestAppContext) {
    let (win, mut v, rx) = mounted(cx, false);
    for id in [OV, SB, TOOL] {
        if id == TOOL {
            win.update(&mut v, |ws, w, cx| {
                open(ws, Tool::Review, w, cx);
                resize(ws, Some(428.), cx);
            })
            .unwrap();
            v.run_until_parked();
        }
        let p = rect(&mut v, id).center();
        let mv = |v: &mut View, dx| {
            v.simulate_mouse_move(
                point(p.x + px(dx), p.y),
                MouseButton::Left,
                Modifiers::none(),
            )
        };
        v.simulate_mouse_down(p, MouseButton::Left, Modifiers::none());
        mv(&mut v, 12.);
        let (sw, tw) = match id {
            SB => (376., 380.),
            TOOL => (340., 416.),
            _ => (364., 396.),
        };
        check(&mut v, false, id == TOOL, sw, tw);
        press(&mut v, FLIP);
        mv(&mut v, 60.);
        check(&mut v, true, id == TOOL, sw, tw);
        press(&mut v, FLIP);
        mv(&mut v, 80.);
        v.simulate_mouse_up(p, MouseButton::Left, Modifiers::none());
        check(&mut v, false, id == TOOL, sw, tw);
        press(&mut v, FLIP);
        drag(&mut v, id, 16.);
        let (sw, tw) = if id == SB {
            (sw - 16., tw)
        } else {
            (sw, tw + 16.)
        };
        check(&mut v, true, id == TOOL, sw, tw);
        double(&mut v, id);
        check(
            &mut v,
            true,
            id == TOOL,
            if id == OV { 364. } else { 340. },
            380.,
        );
        press(&mut v, FLIP);
    }
    assert!(rx.is_empty());
}

#[gpui::test]
fn hidden_owners_do_not_reappear_or_leave_sashes(cx: &mut TestAppContext) {
    let (_, mut v, rx) = mounted(cx, true);
    press(&mut v, "secondary-b");
    press(&mut v, FLIP);
    for name in [SIDE, SB, OV] {
        assert!(v.debug_bounds(name).is_none(), "{name}");
    }
    assert_eq!(rect(&mut v, TOOLS).left(), px(81.));
    click(&mut v, "portal-overview-toggle");
    assert_eq!(rect(&mut v, CHAT).size.width, px(1512.));
    press(&mut v, FLIP);
    for name in [SIDE, SB, OV, TOOL, TOOLS, OVERVIEW] {
        assert!(v.debug_bounds(name).is_none(), "{name}");
    }
    press(&mut v, FLIP);
    click(&mut v, "portal-overview-toggle");
    click(&mut v, "portal-sidebar-toggle");
    check(&mut v, true, true, 364., 428.);
    assert!(rx.is_empty());
}

#[gpui::test]
fn sheets_keep_their_original_edges_and_do_not_lend_keys_to_the_chat(cx: &mut TestAppContext) {
    let (win, mut v, rx) = mounted(cx, false);
    press(&mut v, FLIP);
    cx.update(|cx| cx.set_reduce_motion(true));
    for width in [560., 900.] {
        v.simulate_resize(size(px(width), px(820.)));
        v.run_until_parked();
        for s in [SB, OV, TOOL, SIDE, OVERVIEW] {
            assert!(v.debug_bounds(s).is_none());
        }
        press(&mut v, "secondary-b");
        assert_eq!(
            rect(&mut v, "side-sheet").left(),
            px(if width == 560. { 0. } else { 80. })
        );
        press(&mut v, "escape");
        click(&mut v, "portal-overview-toggle");
        let sheet = rect(&mut v, "side-sheet");
        assert_eq!(sheet.right(), px(width));
        press(&mut v, FLIP);
        assert_eq!(rect(&mut v, "side-sheet"), sheet);
        assert!(win.read_with(&v, |ws, _| ws.shell.panes_flipped).unwrap());
        press(&mut v, "escape");
        assert!(v.debug_bounds("side-sheet").is_none());
    }
    press(&mut v, FLIP);
    v.simulate_resize(size(px(1600.), px(900.)));
    v.run_until_parked();
    check(&mut v, false, false, 364., 408.);
    assert!(rx.is_empty());
}

#[gpui::test]
fn browser_and_screen_replace_overview_without_inheriting_its_handle(cx: &mut TestAppContext) {
    let (win, mut v, rx) = mounted(cx, false);
    // On the right the pane starts below the window's own buttons, where it has them.
    let buttons = if win.read_with(&v, |ws, _| ws.shell.window_controls).unwrap() {
        wings_shell::window_controls::WINDOW_CONTROLS_HEIGHT
    } else {
        0.
    };
    for (mode, id) in [
        (RightPaneMode::Browser, "portal-browser-pane"),
        (RightPaneMode::BotScreen, "portal-bot-screen-pane"),
    ] {
        win.update(&mut v, |ws, _, cx| {
            ws.browser_pane.mode = mode;
            ws.browser_pane.width_px = 636.;
            cx.notify();
        })
        .unwrap();
        v.run_until_parked();
        let old = rect(&mut v, id);
        press(&mut v, FLIP);
        let now = rect(&mut v, id);
        assert_eq!(now.left(), px(81.));
        assert_eq!(old.right(), px(1593.));
        assert_eq!(old.size.width, now.size.width);
        assert_eq!(old.size.height + px(buttons), now.size.height);
        assert_eq!(rect(&mut v, TOOLS).size.width, px(636.));
        for hidden in [OV, TOOL, OVERVIEW] {
            assert!(v.debug_bounds(hidden).is_none());
        }
        assert!(
            win.read_with(&v, |ws, _| ws.browser_pane.mode == mode
                && ws.shell.overview_open)
                .unwrap()
        );
        press(&mut v, FLIP);
        assert_eq!(rect(&mut v, id), old);
    }
    assert!(rx.is_empty());
}

fn wait_terminal_open(win: &WindowHandle<Ws>, v: &mut View) {
    v.background_executor.allow_parking();
    for _ in 0..6_000 {
        v.run_until_parked();
        if win.read_with(v, terminal::is_open).expect("window") {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("timed out waiting for synthetic terminal to open");
}

#[gpui::test]
fn terminal_keeps_focus_and_does_not_receive_the_flip_as_control_input(cx: &mut TestAppContext) {
    use super::test_gateway::{Dir, Gateway, open_window, settle, wait};
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut v) = open_window(cx, &gateway, &dir.str());
    v.simulate_resize(size(px(1600.), px(900.)));
    win.update(&mut v, |ws, w, cx| open(ws, Tool::Terminal, w, cx))
        .unwrap();
    wait_terminal_open(&win, &mut v);
    settle(&win, &mut v);
    assert_eq!(gateway.seen("/api/host-terminal").len(), 1);
    gateway.forget();
    let owner = v.update(|w, cx| w.focused(cx).unwrap());
    press(&mut v, FLIP);
    assert!(rect(&mut v, TOOLS).left() < rect(&mut v, CHAT).left());
    win.update(&mut v, |ws, w, cx| {
        assert!(owner.is_focused(w) && owner.is_rendered(w));
        assert!(terminal::has_focus(ws, w, cx));
    })
    .unwrap();
    cx.update(|cx| set_stored(Some(r#"{"view.flipPanes":["mod+alt+u"]}"#), cx));
    press(&mut v, "secondary-alt-u");
    assert!(rect(&mut v, TOOLS).left() > rect(&mut v, CHAT).left());
    cx.update(|cx| set_stored(Some(r#"{"view.flipPanes":[]}"#), cx));
    press(&mut v, "ctrl-\\");
    v.simulate_input("x");
    wait(&win, &mut v, "unbound control input", |_| {
        gateway.host().typed().ends_with(b"x")
    });
    assert_eq!(gateway.host().typed(), b"\x1cx");
    settle(&win, &mut v);
    assert!(gateway.all().is_empty());
    assert_eq!(gateway.host().running(), 1);
}

#[gpui::test]
fn a_modal_or_secondary_page_keeps_the_shortcut(cx: &mut TestAppContext) {
    use wings_shell::model::NavDestination;
    let (win, mut v, mut rx) = mounted(cx, false);
    let quiet = |v: &mut View, rx: &mut Rx| {
        let before = rx.len();
        press(v, FLIP);
        assert_eq!(rx.len(), before);
    };
    press(&mut v, "secondary-k");
    assert!(
        win.read_with(&v, |ws, _| ws.shell.command_palette_open)
            .unwrap()
    );
    quiet(&mut v, &mut rx);
    assert!(
        win.read_with(&v, |ws, _| ws.shell.command_palette_open
            && !ws.shell.panes_flipped)
            .unwrap()
    );
    press(&mut v, "escape");
    quiet(&mut v, &mut rx);
    check(&mut v, true, false, 364., 408.);
    win.update(&mut v, |ws, w, cx| {
        ws.shell.active_nav = NavDestination::Settings;
        w.focus(&ws.focus, cx);
        cx.notify();
    })
    .unwrap();
    v.run_until_parked();
    quiet(&mut v, &mut rx);
    for id in [SIDE, OVERVIEW, SB, OV] {
        assert!(v.debug_bounds(id).is_none());
    }
    win.update(&mut v, |ws, _, cx| {
        assert_eq!(ws.shell.active_nav, NavDestination::Settings);
        ws.shell.active_nav = NavDestination::Chats;
        cx.notify();
    })
    .unwrap();
    v.run_until_parked();
    check(&mut v, true, false, 364., 408.);
    while let Ok(cmd) = rx.try_recv() {
        match cmd {
            wings_protocol::api::Command::Rpc { method, .. } => {
                println!("route or palette request {method}");
                assert!(matches!(
                    method.as_str(),
                    "session.control.read" | "config.get"
                ));
            }
            _ => panic!("unexpected command"),
        }
    }
}
#[gpui::test]
fn mirroring_with_a_pending_command_or_an_obscuring_sheet_is_not_a_reply(cx: &mut TestAppContext) {
    use crate::globals::ProtocolClientGlobal as Client;
    use gpui::BorrowAppContext;
    use serde_json::json;
    let (win, mut v, mut rx) = mounted(cx, false);
    win.update(&mut v, |ws, w, cx| {
        cx.update_global::<Client, _>(|client, _| {
            client.0.tabs[0].chat.ask(
                json!("pending"),
                None,
                true,
                json!({"command":"example", "choices":["once","deny"]}),
            );
        });
        ws.project_client_now(cx);
        w.focus(&ws.focus, cx);
        cx.notify();
    })
    .unwrap();
    v.run_until_parked();
    while let Ok(cmd) = rx.try_recv() {
        assert!(
            matches!(cmd,wings_protocol::api::Command::Rpc{method,..} if method=="session.control.read")
        );
    }
    let pending = |v: &View| {
        win.read_with(v, |ws, _| {
            let t = &ws.workspace.transcript;
            let card = t
                .messages
                .iter()
                .find_map(|m| m.approval.clone())
                .expect("card on screen");
            assert!(!card.waiting && t.approval_ui.sent.is_none());
            assert!(ws.live.approval_decisions.contains_key(&card.id));
            card
        })
        .unwrap()
    };
    let old = pending(&v);
    press(&mut v, FLIP);
    assert!(rect(&mut v, SIDE).left() > rect(&mut v, CHAT).left());
    assert_eq!(pending(&v), old);
    v.simulate_resize(size(px(560.), px(820.)));
    v.run_until_parked();
    click(&mut v, "portal-overview-toggle");
    let sheet = rect(&mut v, "side-sheet");
    for key in [FLIP, "enter", "space", "a"] {
        press(&mut v, key);
        assert_eq!(rect(&mut v, "side-sheet"), sheet);
        assert_eq!(pending(&v), old);
    }
    press(&mut v, "escape");
    assert!(v.debug_bounds("side-sheet").is_none());
    assert_eq!(pending(&v), old);
    assert!(rx.is_empty());
    v.simulate_resize(size(px(1440.), px(900.)));
    v.run_until_parked();
    assert!(rect(&mut v, SIDE).left() > rect(&mut v, CHAT).left());
    assert!(rx.is_empty());
}
#[gpui::test]
fn files_tracks_the_moved_divider_while_the_editor_keeps_the_draft(cx: &mut TestAppContext) {
    let (win, mut v, rx) = mounted(cx, false);
    v.simulate_resize(size(px(1440.), px(900.)));
    win.update(&mut v, |ws, w, cx| {
        ws.shell.rail_collapsed = false;
        ws.shell.set_sidebar_width(340.);
        open(ws, Tool::Files, w, cx);
        resize(ws, None, cx);
        ws.focus_composer(w, cx);
        cx.notify();
    })
    .unwrap();
    v.run_until_parked();
    v.simulate_input("Pane owner check");
    let expect = |v: &mut View, xs: [f32; 4]| {
        let files = rect(v, TOOLS);
        let side = rect(v, SIDE);
        let chat = rect(v, CHAT);
        let (first, last) = if files.left() < side.left() {
            (files, side)
        } else {
            (side, files)
        };
        assert_eq!(
            [first.left(), first.right(), last.left(), last.right()],
            xs.map(px)
        );
        assert_eq!((chat.left(), chat.right()), (first.right(), last.left()));
        assert!(v.debug_bounds("files-pane").is_some());
        win.update(v, |ws, w, cx| {
            assert_eq!(state(ws).front(), Some(Tool::Files));
            assert!(ws.composer_input.focus_handle(cx).is_focused(w));
            assert_eq!(ws.composer_input.read(cx).text(), "Pane owner check");
        })
        .unwrap();
        assert!(rx.is_empty());
    };
    expect(&mut v, [201., 541., 1053., 1433.]);
    press(&mut v, FLIP);
    expect(&mut v, [201., 581., 1093., 1433.]);
    drag(&mut v, TOOL, 32.);
    expect(&mut v, [201., 613., 1093., 1433.]);
    drag(&mut v, SB, 16.);
    expect(&mut v, [201., 613., 1109., 1433.]);
    press(&mut v, FLIP);
    expect(&mut v, [201., 525., 1021., 1433.]);
}
// A full traversal, not an implicit mouse click: the keyboard ring identifies
// each physical handle. The same handle must own keys on its new edge.
fn separator_has_ring(v: &mut View, id: &'static str) -> bool {
    let r = rect(v, id);
    let ring = Bounds::new(
        point(r.left() - px(1.), r.top()),
        size(px(4.), r.size.height),
    );
    v.update(|w, _| {
        w.painted_quads()
            .iter()
            .any(|q| q.bounds == ring.scale(w.scale_factor()))
    })
}

#[gpui::test]
fn each_tab_stop_stays_with_its_owner_when_the_shortcut_moves_it(cx: &mut TestAppContext) {
    let (win, mut v, rx) = mounted(cx, true);
    let walk = |v: &mut View, forward: bool| {
        win.update(v, |ws, w, cx| w.focus(&ws.focus, cx)).unwrap();
        let mut seen = Vec::new();
        let mut stops = Vec::new();
        loop {
            let f = v.update(|w, cx| {
                if forward {
                    w.focus_next(cx);
                } else {
                    w.focus_prev(cx);
                }
                w.focused(cx).unwrap()
            });
            v.run_until_parked();
            if seen.contains(&f) {
                break;
            }
            seen.push(f.clone());
            assert!(seen.len() < 256);
            for id in [SB, TOOL] {
                if separator_has_ring(v, id) {
                    stops.push((id, f.clone()));
                }
            }
        }
        stops
    };
    press(&mut v, "secondary-l");
    let stops = walk(&mut v, true);
    assert_eq!(stops.iter().map(|s| s.0).collect::<Vec<_>>(), [SB, TOOL]);
    for (id, handle) in &stops {
        v.update(|w, cx| w.focus(handle, cx));
        press(&mut v, FLIP);
        v.update(|w, _| assert!(handle.is_focused(w) && handle.is_rendered(w)));
        assert!(separator_has_ring(&mut v, id));
        press(&mut v, "right");
        if *id == SB {
            check(&mut v, true, true, 348., 428.);
        } else {
            check(&mut v, true, true, 364., 444.);
        }
        press(&mut v, "left");
        check(&mut v, true, true, 364., 428.);
        assert_eq!(walk(&mut v, false), stops);
        press(&mut v, FLIP);
        check(&mut v, false, true, 364., 428.);
    }
    // The user can hide the currently focused separator and keep using keys.
    v.update(|w, cx| w.focus(&stops[0].1, cx));
    press(&mut v, "secondary-b");
    assert!(v.debug_bounds(SB).is_none());
    v.update(|w, cx| assert!(w.focused(cx).is_some_and(|owner| owner.is_rendered(w))));
    press(&mut v, FLIP);
    press(&mut v, "secondary-b");
    check(&mut v, true, true, 364., 428.);
    assert!(rx.is_empty());
}
