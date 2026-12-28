//! A held Close belongs to the painted viewer, not the next occupant of its pane.
use super::*;
use crate::right_panel;
use gpui::{Keystroke, Modifiers, MouseButton, MouseUpEvent, PlatformInput};

#[path = "bot_screen_gesture_tests.rs"]
mod gesture;

fn open(win: Win, cx: &mut TestAppContext) {
    win.update(cx, |ws, w, cx| {
        let missing = std::env::temp_dir().join("no-screen-webapp");
        assert!(!missing.exists());
        ws.options.webapp_dir = Some(missing);
        open_rec(ws, viewer_target(PROFILE, "local", false), w, cx);
        let bs = &mut ws.browser_pane.bot_screen;
        assert!(bs.host.embed_server().is_none());
        bs.clear_note_for_test();
        bs.mark_ready();
        cx.notify();
    })
    .unwrap();
    cx.run_until_parked();
}

fn current(win: Win, cx: &TestAppContext) -> Option<BotScreenTarget> {
    win.read_with(cx, |ws, _| ws.browser_pane.bot_screen.target.clone())
        .unwrap()
}

fn held(cx: &mut TestAppContext, key: &'static str, repaint: bool) {
    let mut pair = Pair::new(cx, Front::Same);
    open(pair.a, cx);
    let original = current(pair.a, cx).unwrap();
    if key == "tool-tab-screen-close" {
        pair.b
            .update(cx, |ws, w, cx| {
                right_panel::open(ws, right_panel::Tool::Artifact, w, cx);
                right_panel::show_overview(ws, cx);
            })
            .unwrap();
    }
    let before = pair.snapshot(cx);
    let mut v = VisualTestContext::from_window(pair.b.into(), cx);
    // Reveal, close/reopen the identical target, switch in place, and switch back (ABA).
    for path in [&[PROFILE][..], &[], &["alpha"], &["alpha", PROFILE]] {
        let replaced = path != [PROFILE];
        let expected = viewer_target(path.last().copied().unwrap_or(PROFILE), "local", false);
        open(pair.b, cx);
        let position = v.debug_bounds(key).expect("Close").center();
        let (button, modifiers) = (MouseButton::Left, Modifiers::none());
        v.simulate_mouse_down(position, button, modifiers);
        assert!(v.debug_bounds("bot-screen-hosted-surface").is_some());
        v.update(|w, app| {
            let root = w.root::<WingsWorkspace>().flatten().unwrap();
            root.update(app, |ws, cx| {
                if path.is_empty() {
                    pane::close_pane(ws, cx);
                    open_rec(ws, original.clone(), w, cx);
                }
                for profile in path {
                    let target = viewer_target(profile, "local", false);
                    let reused =
                        open_target_with(ws, target, |_, _, _| panic!("reuse host"), w, cx);
                    assert_eq!(reused.unwrap(), !replaced);
                }
                let bs = &ws.browser_pane.bot_screen;
                assert!(bs.host.embed_server().is_none());
                assert_eq!(bs.target.as_ref(), Some(&expected));
            });
            // Dispatch within this update so its effects cannot repaint the old listener first.
            if !repaint {
                w.dispatch_event(
                    PlatformInput::MouseUp(MouseUpEvent {
                        position,
                        button,
                        modifiers,
                        click_count: 1,
                    }),
                    app,
                );
            }
        });
        if repaint {
            cx.run_until_parked();
            assert_eq!(v.debug_bounds("bot-screen-fallback").is_some(), replaced);
            assert_eq!(v.debug_bounds(key).unwrap().center(), position);
            v.simulate_mouse_up(position, button, modifiers);
        }
        cx.run_until_parked();
        assert_eq!(
            current(pair.b, cx),
            replaced.then_some(expected),
            "{key} {path:?}"
        );
        assert_eq!(pair.snapshot(cx), before);
        pair.quiet();
        if replaced {
            assert_eq!(v.debug_bounds(key).unwrap().center(), position);
            v.simulate_click(position, modifiers);
            cx.run_until_parked();
        }
        assert!(v.debug_bounds(key).is_none());
        assert_eq!(current(pair.b, cx), None);
        assert_eq!(current(pair.a, cx).as_ref(), Some(&original));
        assert_eq!(pair.snapshot(cx), before);
        pair.quiet();
    }
}

#[gpui::test]
fn toolbar_before_repaint(cx: &mut TestAppContext) {
    held(cx, "bot-screen-close", false);
}
#[gpui::test]
fn toolbar_after_repaint(cx: &mut TestAppContext) {
    held(cx, "bot-screen-close", true);
}
#[gpui::test]
fn tab_before_repaint(cx: &mut TestAppContext) {
    held(cx, "tool-tab-screen-close", false);
}
#[gpui::test]
fn tab_after_repaint(cx: &mut TestAppContext) {
    held(cx, "tool-tab-screen-close", true);
}

#[gpui::test]
fn keyboard_closes_the_current_viewer(cx: &mut TestAppContext) {
    let mut pair = Pair::new(cx, Front::Same);
    open(pair.a, cx);
    open(pair.b, cx);
    let before = pair.snapshot(cx);
    let mut v = VisualTestContext::from_window(pair.b.into(), cx);
    let position = v.debug_bounds("bot-screen-toolbar").unwrap().center();
    v.simulate_click(position, Modifiers::none());
    let os = v.update(|w, cx| {
        let root = w.root::<WingsWorkspace>().flatten().unwrap();
        w.focus(&root.read(cx).focus.clone(), cx);
        cx.platform_info().os
    });
    v.dispatch_keystroke(
        pair.b.into(),
        Keystroke::parse_with_os("secondary-w", os).unwrap(),
    );
    cx.run_until_parked();
    assert!(current(pair.a, cx).is_some());
    assert_eq!(current(pair.b, cx), None);
    assert_eq!(pair.snapshot(cx), before);
    pair.quiet();
}
