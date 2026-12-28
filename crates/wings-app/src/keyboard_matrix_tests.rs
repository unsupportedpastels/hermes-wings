//! Mounted workspace keyboard ownership checks. Send actual down/repeat/up events;
//! a fresh down must still work even if another window received the release.
use super::*;
use gpui::{KeyDownEvent, KeyUpEvent, PlatformInput};

fn down(w: &mut Window, cx: &mut App, key: &str, held: bool) -> bool {
    let mut keystroke = Keystroke::parse_with_os(key, cx.platform_info().os).unwrap();
    if key == "space" {
        keystroke.key_char = Some(" ".into());
    }
    w.dispatch_event(
        PlatformInput::KeyDown(KeyDownEvent {
            keystroke,
            is_held: held,
            prefer_character_input: false,
        }),
        cx,
    )
    .propagate
}

fn up(w: &mut Window, cx: &mut App, key: &str) {
    w.dispatch_event(
        PlatformInput::KeyUp(KeyUpEvent {
            keystroke: Keystroke::parse_with_os(key, cx.platform_info().os).unwrap(),
        }),
        cx,
    );
}

fn second_window(cx: &mut TestAppContext) -> VisualTestContext {
    let win = cx.open_window(size(px(940.0), px(720.0)), |_, cx| {
        Ws::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            RuntimeOptions::default(),
            cx,
        )
    });
    let mut second = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut second, |ws, w, cx| {
        w.activate_window();
        ws.project_client_now(cx);
        ws.sync_from_client(w, cx);
        w.focus(&ws.focus, cx);
        cx.notify();
    })
    .unwrap();
    second.run_until_parked();
    second
}

#[gpui::test]
fn repeats_from_another_window_cannot_act_here(cx: &mut TestAppContext) {
    for key in ["enter", "escape", "space"] {
        let mut dest = FrRig::open(cx, false);
        dest.with(|ws, _, _| {
            ws.secondary
                .upstream()
                .shared_client()
                .write()
                .unwrap()
                .take();
        });
        dest.set_origin(Origin::Composer);
        if key == "escape" {
            assert!(matrix::open_surface(
                &mut dest,
                "rename_modal",
                Origin::Composer
            ));
        }
        if key == "space" {
            // A previous Space in the same field lost its release to the other window.
            dest.vcx.update(|w, cx| {
                down(w, cx, key, false);
            });
        }
        let mut source = second_window(cx);
        source.update(|w, cx| {
            if key == "space" {
                up(w, cx, key);
            }
            down(w, cx, key, false);
        });
        source.run_until_parked();
        dest.with(|_, w, _| w.activate_window());
        // The two views share a draft. Put the caret in that same field again
        // after the legitimate Space in the other window has been projected.
        if key == "space" {
            dest.set_origin(Origin::Composer);
        }
        dest.drain();
        let propagated = dest.vcx.update(|w, cx| down(w, cx, key, true));
        dest.vcx.run_until_parked();
        dest.vcx.update(|w, cx| up(w, cx, key));
        dest.vcx.run_until_parked();
        let sent: Vec<_> = std::iter::from_fn(|| dest.rx.try_recv().ok())
            .filter_map(|c| match c {
                Command::Rpc { method, .. } => Some(method),
                _ => None,
            })
            .collect();
        let text = dest.with(|ws, _, cx| ws.composer_input.read(cx).text().to_string());
        assert_eq!(text, "abcd", "{key}: sent {sent:?}");
        assert!(
            !propagated && sent.is_empty(),
            "{key}: propagated={propagated}, sent {sent:?}"
        );
        if key == "enter" {
            dest.key("enter");
            let count = std::iter::from_fn(|| dest.rx.try_recv().ok())
                .filter(|c| matches!(c, Command::Rpc {method,..} if method=="prompt.submit"))
                .count();
            assert_eq!(count, 1, "fresh Enter after foreign release");
        }
        if key == "escape" {
            assert!(matrix::is_surface_open(&mut dest, "rename_modal"));
            dest.key("escape");
            assert!(!matrix::is_surface_open(&mut dest, "rename_modal"));
        }
        source.update(|w, _| w.remove_window());
        dest.close();
    }
}
#[gpui::test]
fn bare_enter_requires_an_empty_box_even_after_focus_returns_to_chat(cx: &mut TestAppContext) {
    for key in ["enter", "ctrl-enter", "cmd-enter"] {
        let mut rig = FrRig::open(cx, true);
        rig.with(|ws, _, _| {
            ws.secondary
                .upstream()
                .shared_client()
                .write()
                .unwrap()
                .take();
        });
        rig.set_origin(Origin::Composer);
        rig.with(|ws, w, cx| {
            ws.workspace.composer.focused = false;
            ws.restore_root_focus(Some(w), cx);
        });
        assert_eq!(rig.focus_name(), "root");
        rig.key(key);
        assert_eq!(rig.approval_replied(), None, "{key} with draft");
        assert_eq!(
            rig.with(|ws, _, cx| ws.composer_input.read(cx).text().to_string()),
            "abcd"
        );
        rig.set_origin(Origin::Chat);
        rig.vcx.update(|w, cx| {
            down(w, cx, key, false);
            down(w, cx, key, true);
            up(w, cx, key);
        });
        rig.vcx.run_until_parked();
        let answers = std::iter::from_fn(|| rig.rx.try_recv().ok())
            .filter_map(|c| match c {
                Command::Rpc { method, params, .. } if method == "approval.respond" => {
                    Some(params["choice"].clone())
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(answers, [json!("once")]);
        rig.close();
    }
}
#[path = "keyboard_overlays_tests.rs"]
mod overlays;
