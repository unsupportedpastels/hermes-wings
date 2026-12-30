//! The panel over a split window: it shows and serves the pane in front, over
//! the real client and two sockets that carry the same chat ID.
use super::socket::{Gateway, click, panel, press, until};
use super::*;
use crate::{
    RuntimeOptions,
    bootstrap::install_app_menus,
    fixture_loader::LoadedWorkspace,
    globals::{ProtocolClientGlobal as Client, register_globals},
    live_client::live_pump,
    runtime::RuntimeHandle,
    workspace::ConnectionMode,
};
use gpui::{Modifiers, TestAppContext, VisualTestContext as V, point};
use wings_protocol::{api::Connection, core::Phase};
use wings_shell::model::ShellAction;

struct Rig {
    gateway: Gateway,
    win: WindowHandle<Ws>,
    /// The default agent's view on the left, the other agent's on the right.
    views: [u64; 2],
}

fn window(cx: &mut TestAppContext, opts: &RuntimeOptions) -> WindowHandle<Ws> {
    let opts = opts.clone();
    cx.open_window(size(px(1200.), px(800.)), |w, cx| {
        let empty = LoadedWorkspace::empty(None);
        let mut ws = Ws::from_loaded(empty, ConnectionMode::Connected, opts, cx);
        live_pump::sync_for_window(&mut ws, w, cx, false);
        ws.focus_composer(w, cx);
        ws
    })
}

fn start(cx: &mut TestAppContext) -> Rig {
    crate::install_test_guards();
    let gateway = Gateway::start();
    let opts = RuntimeOptions {
        fixture_mode: false,
        ..Default::default()
    };
    cx.update(|cx| {
        register_globals(cx, opts.clone(), Some(RuntimeHandle::start()));
        install_app_menus(cx);
        crate::keymap_glue::register_test_hook("view.toggleHud", toggle, cx);
        cx.global_mut::<Client>().0.connect(Connection {
            url: gateway.url.clone(),
            profile: "default".into(),
            token: "synthetic".into(),
            ..Default::default()
        });
    });
    until(cx, "roster", |c| {
        c.phase == Phase::Online && c.agent_profiles().iter().any(|p| p == "scout")
    });
    cx.update(|cx| cx.global_mut::<Client>().0.open_session("twin"));
    until(cx, "first", |c| c.chat.id == "twin");
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Client>().0;
        assert!(c.open_session_in_new_tab("scout", "twin"));
    });
    until(cx, "second", |c| {
        c.profile() == "scout" && c.phase == Phase::Online && c.chat.id == "twin"
    });
    let views = cx.read_global::<Client, _>(|g, _| {
        ["default", "scout"].map(|name| {
            let tab = g.0.tabs.iter().find(|t| t.profile == name).unwrap();
            tab.view_id
        })
    });
    let win = window(cx, &opts);
    let mut v = V::from_window(win.into(), cx);
    v.update(|w, _| w.activate_window());
    v.run_until_parked();
    // The left chat in front, the other dragged beside it.
    show(cx, win, views[0]);
    let id = tab_id(cx, win, views[1]);
    let name: &'static str = Box::leak(format!("portal-tab-{id}").into());
    let from = v.debug_bounds(name).expect(name).center();
    let stage = win
        .read_with(cx, |ws, _| ws.transcript_scroll.bounds())
        .unwrap();
    let to = point(stage.right() - px(8.), stage.center().y);
    v.simulate_mouse_move(from, None, Modifiers::none());
    v.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    v.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
    v.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    v.run_until_parked();
    win.read_with(cx, |ws, cx| {
        assert!(ws.showing_split());
        assert_eq!(ws.front_chat(), Some(views[1]));
        assert!(ws.front_pane(cx).is_some());
    })
    .unwrap();
    Rig {
        gateway,
        win,
        views,
    }
}

fn tab_id(cx: &mut TestAppContext, win: WindowHandle<Ws>, view: u64) -> String {
    win.read_with(cx, |ws, _| {
        let mut all = ws.live.tab_view_ids.iter();
        all.find(|(_, v)| **v == view).unwrap().0.clone()
    })
    .unwrap()
}

/// What another window's menu, a notification or a plugin does to the hidden window.
fn show(cx: &mut TestAppContext, win: WindowHandle<Ws>, view: u64) {
    let id = tab_id(cx, win, view);
    win.update(cx, |ws, w, cx| {
        ws.handle_shell_action(ShellAction::SelectTab(id), w, cx)
    })
    .unwrap();
    cx.run_until_parked();
}

fn drafts(cx: &mut TestAppContext, views: [u64; 2]) -> [String; 2] {
    cx.read_global::<Client, _>(|g, _| {
        views.map(|v| g.0.tabs[g.0.index_of(v).unwrap()].draft.clone())
    })
}

#[gpui::test]
fn hud_over_a_split_serves_the_pane_in_front_and_follows_it(cx: &mut TestAppContext) {
    let rig = start(cx);
    let mut main = V::from_window(rig.win.into(), cx);
    main.simulate_input("right");
    main.run_until_parked();
    assert_eq!(drafts(cx, rig.views), ["", "right"]);
    press(&mut main, "secondary-shift-h");
    let mut hud = panel(cx);
    hud.simulate_input(" pane");
    hud.run_until_parked();
    assert_eq!(drafts(cx, rig.views), ["", "right pane"]);
    show(cx, rig.win, rig.views[0]);
    hud.run_until_parked();
    hud.simulate_input("left");
    hud.run_until_parked();
    assert_eq!(drafts(cx, rig.views), ["left", "right pane"]);

    // Send goes to the chat on show, whatever tab the client has selected.
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Client>().0;
        let other = c.index_of(rig.views[1]).unwrap();
        c.select_silent(other);
    });
    press(&mut hud, "enter");
    let left = rig.views[0];
    until(cx, "reply", |c| {
        let tab = &c.tabs[c.index_of(left).unwrap()];
        tab.chat.busy && tab.chat.seq == 4
    });
    let sent = rig.gateway.calls("prompt.submit");
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1["text"], "left");
    assert_eq!(sent[0].1["profile"], "default");
    assert_eq!(drafts(cx, rig.views), ["", "right pane"]);

    // Escape stops that turn and leaves both the panel and the neighbor.
    press(&mut hud, "escape");
    until(cx, "stop", |_| {
        !rig.gateway.calls("session.interrupt").is_empty()
    });
    let stopped = rig.gateway.calls("session.interrupt");
    assert_eq!(stopped.len(), 1);
    assert_eq!(stopped[0].0, sent[0].0, "the same socket");
    assert_eq!(cx.update(|cx| cx.windows().len()), 2);
    click(&mut hud, "hud-exit");
    assert_eq!(cx.update(|cx| cx.windows().len()), 1);
    show(cx, rig.win, rig.views[1]);
    main.run_until_parked();
    main.simulate_input("!");
    main.run_until_parked();
    assert_eq!(drafts(cx, rig.views), ["", "right pane!"]);
    assert_eq!(rig.gateway.calls("session.resume").len(), 2);
}

#[gpui::test]
fn a_cut_socket_leaves_both_panes_and_the_panel_their_text(cx: &mut TestAppContext) {
    let rig = start(cx);
    let mut main = V::from_window(rig.win.into(), cx);
    main.simulate_input("right");
    show(cx, rig.win, rig.views[0]);
    main.simulate_input("left");
    main.run_until_parked();
    press(&mut main, "secondary-shift-h");
    let mut hud = panel(cx);
    let before = rig.gateway.calls("session.resume").len();
    let id = |cx: &mut TestAppContext| {
        let front = rig.win.read_with(cx, |ws, cx| ws.front_pane(cx)).unwrap();
        front.expect("an editor in front").entity_id()
    };
    let editor = id(cx);
    rig.gateway.cut();
    until(cx, "loss", |c| c.phase != Phase::Online);
    let started = std::time::Instant::now();
    while started.elapsed() < Duration::from_secs(10) {
        // The wait before a new attempt runs on the test's clock.
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        cx.update(live_pump::pump_once);
        if rig.gateway.calls("session.resume").len() == before + 2 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    until(cx, "return", |c| {
        rig.views.into_iter().all(|v| {
            let tab = &c.tabs[c.index_of(v).unwrap()];
            c.phase_for(tab) == Phase::Online && !c.opening_tab(v)
        })
    });
    assert_eq!(id(cx), editor, "the editor was replaced");
    hud.simulate_input(" too");
    hud.run_until_parked();
    assert_eq!(drafts(cx, rig.views), ["left too", "right"]);
    press(&mut hud, "secondary-shift-h");
    assert_eq!(cx.update(|cx| cx.windows().len()), 1);
}

/// One panel at a time. Another window can put it away, and its own chat
/// takes nothing from it.
#[gpui::test]
fn the_panel_of_one_window_leaves_the_other_window_alone(cx: &mut TestAppContext) {
    let rig = start(cx);
    let opts = RuntimeOptions {
        fixture_mode: false,
        ..Default::default()
    };
    let other = window(cx, &opts);
    let mut second = V::from_window(other.into(), cx);
    second.run_until_parked();
    let mut main = V::from_window(rig.win.into(), cx);
    main.update(|w, _| w.activate_window());
    press(&mut main, "secondary-shift-h");
    let mut hud = panel(cx);
    assert_eq!(cx.update(|cx| cx.windows().len()), 3);
    hud.simulate_input("mine");
    hud.run_until_parked();
    assert_eq!(drafts(cx, rig.views), ["", "mine"]);
    press(&mut second, "secondary-shift-h");
    assert_eq!(cx.update(|cx| cx.windows().len()), 2);
    rig.win
        .read_with(cx, |ws, _| {
            assert!(ws.showing_split());
            assert_eq!(ws.front_chat(), Some(rig.views[1]));
        })
        .unwrap();
}

/// The panel floats over any window, so what lies behind it must not show
/// through the messages. The artwork of the main window is not drawn here.
#[gpui::test]
fn the_panel_paints_its_own_ground_under_the_messages(cx: &mut TestAppContext) {
    use wings_ui::backdrop::{Backdrop, Glass, WindowLook};
    let rig = start(cx);
    let look = WindowLook {
        glass: Some(Glass {
            tint: 40,
            ..Default::default()
        }),
        fade: 0,
    };
    let through = Backdrop {
        dark: look,
        light: look,
        ..Backdrop::NONE
    };
    rig.win
        .update(cx, |ws, _, cx| {
            ws.theme = ws.theme.with_backdrop(through);
            cx.notify();
        })
        .unwrap();
    let mut main = V::from_window(rig.win.into(), cx);
    press(&mut main, "secondary-shift-h");
    let mut hud = panel(cx);
    let theme = rig.win.read_with(cx, |ws, _| ws.theme).unwrap();
    assert!(theme.has_backdrop(), "the case is not set up");
    hud.update(|w, _| {
        let whole = w.viewport_size().scale(w.scale_factor());
        let solid = w
            .painted_quads()
            .into_iter()
            .any(|q| q.bounds.size == whole && q.background == theme.stage().into());
        assert!(solid, "nothing solid under the whole panel");
    });
}

/// The window behind the panel is hidden. Its chats still count as seen, the
/// one in front and its neighbor, until the panel goes.
#[gpui::test]
fn chats_behind_the_panel_count_as_seen_until_it_closes(cx: &mut TestAppContext) {
    let rig = start(cx);
    let seen = |cx: &mut TestAppContext| {
        let root = rig.win.entity(cx).unwrap();
        let mut all = root.read_with(cx, |ws, _| {
            let host = ws.live.splits.as_ref().unwrap().host.as_ref().unwrap();
            rig.views.map(|view| host.chat(view)).to_vec()
        });
        all.push(root);
        all.iter()
            .map(|chat| chat.update(cx, |ws, cx| seen_when(ws, false, cx)))
            .collect::<Vec<_>>()
    };
    assert_eq!(seen(cx), [false; 3]);
    let mut main = V::from_window(rig.win.into(), cx);
    press(&mut main, "secondary-shift-h");
    let mut hud = panel(cx);
    assert_eq!(seen(cx), [true; 3]);
    // The gateway is told that the person is here, not that the window is hidden.
    let typing = |cx: &mut TestAppContext| rig.win.update(cx, |_, w, cx| focused(w, cx)).unwrap();
    assert!(typing(cx));
    let other = window(cx, &RuntimeOptions::default());
    other.update(cx, |_, w, _| w.activate_window()).unwrap();
    cx.run_until_parked();
    assert!(!typing(cx));
    press(&mut hud, "secondary-shift-h");
    assert_eq!(seen(cx), [false; 3]);
}
