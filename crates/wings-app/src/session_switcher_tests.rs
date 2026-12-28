use gpui::{
    KeyUpEvent, Keystroke, Modifiers, MouseButton, MouseDownEvent, TestAppContext,
    VisualTestContext as Vcx, WindowHandle, point, px,
};
use serde_json::json;

use super::*;
use crate::bootstrap::install_app_menus;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, install_test_guards};

type Win = WindowHandle<WingsWorkspace>;

fn open(cx: &mut TestAppContext, chats: usize) -> (Win, Vcx) {
    install_test_guards();
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        install_app_menus(cx);
    });
    let sessions: Vec<_> = (1..=chats)
        .map(|n| {
            json!({"id": format!("s{n}"), "title": format!("Chat {n}"), "profile": "default",
                   "source": "desktop"})
        })
        .collect();
    let raw = json!({"agents": [{"name": "default", "is_default": true}], "sessions": sessions});
    let win = cx.add_window(|_, cx| {
        let loaded = LoadedWorkspace::from_value(&raw).expect("fixture");
        let opts = RuntimeOptions::default();
        WingsWorkspace::from_loaded(loaded, ConnectionMode::Fixture, opts, cx)
    });
    let mut vcx = Vcx::from_window(win.into(), cx);
    act(&win, &mut vcx, |ws, w, cx| {
        w.activate_window();
        ws.workspace.composer.focused = false;
        ws.handle_sidebar_action(SidebarAction::SelectSession("s1".into()), w, cx);
        ws.shell.tabs.retain(|t| t.active);
        w.focus(&ws.focus.clone(), cx);
    });
    (win, vcx)
}

fn act<R>(
    win: &Win,
    vcx: &mut Vcx,
    f: impl FnOnce(&mut WingsWorkspace, &mut Window, &mut Cx<'_>) -> R,
) -> R {
    let out = win.update(vcx, f).expect("window update");
    vcx.run_until_parked();
    out
}

fn press(win: &Win, vcx: &mut Vcx, spec: &'static str) {
    let key = Keystroke::parse(spec).expect("keystroke");
    vcx.dispatch_keystroke((*win).into(), key);
    vcx.run_until_parked();
}

fn release(vcx: &mut Vcx, spec: &'static str) {
    let keystroke = Keystroke::parse(spec).expect("keystroke");
    vcx.simulate_event(KeyUpEvent { keystroke });
}

fn wait(vcx: &mut Vcx, ms: u64) {
    vcx.executor().advance_clock(Duration::from_millis(ms));
    vcx.run_until_parked();
}

fn chat(win: &Win, vcx: &mut Vcx) -> String {
    act(win, vcx, |ws, _, _| {
        ws.shell.tabs.retain(|t| t.active);
        ws.workspace.active_session_id.clone().unwrap_or_default()
    })
}

fn listed(win: &Win, vcx: &mut Vcx) -> Option<usize> {
    act(win, vcx, |ws, _, _| {
        ws.switcher.open.then_some(ws.switcher.index)
    })
}

#[gpui::test]
fn a_quick_press_goes_straight_to_the_next_chat(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx, 3);
    for want in ["s2", "s3", "s1"] {
        press(&win, &mut vcx, "ctrl-tab");
        assert_eq!(chat(&win, &mut vcx), want);
        release(&mut vcx, "ctrl-tab");
        wait(&mut vcx, 400);
        assert_eq!(listed(&win, &mut vcx), None, "the key was let go in time");
        vcx.simulate_modifiers_change(Modifiers::none());
        assert_eq!(chat(&win, &mut vcx), want, "letting go changes nothing");
    }
    press(&win, &mut vcx, "ctrl-shift-tab");
    vcx.simulate_modifiers_change(Modifiers::none());
    assert_eq!(chat(&win, &mut vcx), "s3");
}

#[gpui::test]
fn holding_shows_the_list_and_release_opens_the_highlighted_chat(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx, 40);
    press(&win, &mut vcx, "ctrl-tab");
    wait(&mut vcx, 219);
    assert_eq!(listed(&win, &mut vcx), None);
    wait(&mut vcx, 1);
    assert_eq!(listed(&win, &mut vcx), Some(1));
    assert!(vcx.debug_bounds("session-switcher").is_some());

    // Another key coming up is not the end of the hold.
    release(&mut vcx, "ctrl-a");
    press(&win, &mut vcx, "ctrl-tab");
    press(&win, &mut vcx, "ctrl-tab");
    press(&win, &mut vcx, "ctrl-shift-tab");
    assert_eq!(listed(&win, &mut vcx), Some(2));
    let ids = act(&win, &mut vcx, |ws, _, _| {
        let rows = ws.switcher.rows.iter();
        rows.map(|r| r.id.clone()).collect::<Vec<_>>()
    });
    assert_eq!(chat(&win, &mut vcx), ids[1], "only the highlight moves");
    // Letting go of Shift alone keeps it open.
    vcx.simulate_modifiers_change(Modifiers::control());
    assert_eq!(listed(&win, &mut vcx), Some(2));

    // Back past the top wraps to the last chat and scrolls to it.
    for _ in 0..3 {
        press(&win, &mut vcx, "ctrl-shift-tab");
    }
    assert_eq!(listed(&win, &mut vcx), Some(39));
    let list = vcx.debug_bounds("session-switcher").expect("list");
    let row = vcx.debug_bounds("session-switcher-row-39").expect("row");
    assert!(row.origin.y >= list.origin.y && row.bottom() <= list.bottom());

    vcx.simulate_modifiers_change(Modifiers::none());
    assert_eq!(listed(&win, &mut vcx), None);
    assert_eq!(chat(&win, &mut vcx), ids[39]);
}

#[gpui::test]
fn fast_presses_show_the_list_at_once(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx, 5);
    for _ in 0..3 {
        press(&win, &mut vcx, "ctrl-tab");
        release(&mut vcx, "ctrl-tab");
    }
    assert_eq!(listed(&win, &mut vcx), Some(3));
    vcx.simulate_modifiers_change(Modifiers::none());
    assert_eq!(chat(&win, &mut vcx), "s4");
}

#[gpui::test]
fn escape_and_leaving_the_window_stay_where_they_are(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx, 4);
    let hold = |vcx: &mut Vcx| {
        press(&win, vcx, "ctrl-tab");
        press(&win, vcx, "ctrl-tab");
        assert!(listed(&win, vcx).is_some());
    };
    hold(&mut vcx);
    press(&win, &mut vcx, "ctrl-escape");
    assert_eq!(listed(&win, &mut vcx), None);
    vcx.simulate_modifiers_change(Modifiers::none());
    assert_eq!(chat(&win, &mut vcx), "s2");

    hold(&mut vcx);
    vcx.deactivate_window();
    assert!(!act(&win, &mut vcx, |ws, _, _| ws.switcher.is_active()));
    vcx.simulate_modifiers_change(Modifiers::none());
    assert_eq!(chat(&win, &mut vcx), "s3");

    // A hold interrupted before the list showed must not show it later.
    act(&win, &mut vcx, |_, w, _| w.activate_window());
    press(&win, &mut vcx, "ctrl-tab");
    vcx.deactivate_window();
    wait(&mut vcx, 400);
    assert_eq!(listed(&win, &mut vcx), None);
}

#[gpui::test]
fn the_mouse_picks_a_chat_or_closes_the_list(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx, 4);
    let mouse = |vcx: &mut Vcx, position, button| {
        vcx.simulate_event(MouseDownEvent {
            position,
            button,
            modifiers: Modifiers::control(),
            click_count: 1,
            first_mouse: false,
        });
    };
    let hold = |vcx: &mut Vcx| {
        press(&win, vcx, "ctrl-tab");
        press(&win, vcx, "ctrl-tab");
    };
    hold(&mut vcx);
    let row = vcx.debug_bounds("session-switcher-row-3").expect("row");
    // macOS reports a Control press as the right button.
    mouse(&mut vcx, row.center(), MouseButton::Right);
    assert_eq!(listed(&win, &mut vcx), None);
    assert_eq!(chat(&win, &mut vcx), "s4");
    vcx.simulate_modifiers_change(Modifiers::none());
    assert_eq!(chat(&win, &mut vcx), "s4");

    hold(&mut vcx);
    mouse(&mut vcx, point(px(4.0), px(4.0)), MouseButton::Left);
    assert_eq!(listed(&win, &mut vcx), None);
    vcx.simulate_modifiers_change(Modifiers::none());
    assert_eq!(chat(&win, &mut vcx), "s1", "only the first press moved");
}

#[gpui::test]
fn order_is_newest_first_and_ignores_folding(_cx: &mut TestAppContext) {
    let row = |id: &str, at: f64, profile: Option<&str>| ChatRowModel {
        id: id.into(),
        updated_at_bits: at.to_bits(),
        profile: profile.map(str::to_owned),
        ..ChatRowModel::default()
    };
    let clusters =
        [("b", 5.0), ("a", 7.0)].map(|(id, at)| wings_sidebar::model::BranchClusterModel {
            parent: row(id, at, Some("default")),
            ..Default::default()
        });
    let sidebar = SidebarState {
        pinned: vec![row("old-pin", 1.0, None), row("theirs", 9.0, Some("lab"))],
        clusters: clusters.into(),
        collapsed_sections: [wings_sidebar::model::SidebarSection::Agents].into(),
        ..SidebarState::default()
    };
    let rows = recent_rows(&sidebar, "default");
    let ids: Vec<_> = rows.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, ["a", "b", "old-pin"]);
}
