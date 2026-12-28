//! Keep a real picker mounted across catalog replies without connecting a transport.
use crate::globals::{ProtocolClientGlobal as Global, register_globals};
use crate::live_client::refetch_tests::harness::synth_runtime;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};
use gpui::{
    BorrowAppContext, Modifiers, MouseButton, MouseUpEvent, PlatformInput, VisualTestContext,
    point, px, size,
};
use serde_json::json;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedReceiver;
use wings_composer::model::{ComposerAction as Action, ComposerMenu as Menu};
use wings_protocol::api::{Command, Event};
use wings_protocol::core::{Client, Phase};
use wings_ui::Theme;

fn catalog(c: &mut Client, rx: &mut UnboundedReceiver<Command>, model: &str, effort: &str) {
    c.load_models();
    let Command::Rpc { id, method, .. } = rx.try_recv().unwrap() else {
        panic!("catalog request")
    };
    assert_eq!(method, "model.options");
    let result = Ok(json!({"model":"alpha", "provider":"nous", "providers":[{
        "slug":"nous", "name":"Nous", "models":["alpha",model,"charlie"],
        "capabilities":{(model):{"reasoning":true,"fast":false,"reasoning_efforts":[effort,"high"]}}
    }]}));
    c.event(Event::Result { id, result });
}

fn picker(
    cx: &mut gpui::TestAppContext,
    run: impl FnOnce(&mut VisualTestContext, &mut UnboundedReceiver<Command>),
) {
    install_test_guards();
    let (handle, mut rx, _events, _wake) = synth_runtime();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), Some(handle)));
    let win = cx.open_window(size(px(1440.), px(900.)), |w, cx| {
        WingsWorkspace::new_for_options(opts, w, cx)
    });
    let v = &mut VisualTestContext::from_window(win.into(), cx);
    win.update(v, |ws, w, cx| {
        ws.connection_mode = ConnectionMode::Connected;
        cx.update_global::<Global, _>(|g, _| {
            g.0.phase = Phase::Online;
            catalog(&mut g.0, &mut rx, "beta", "low");
            g.0.chat.model = g.0.default_model.clone();
            g.0.tabs[0].draft = "intact".into();
        });
        ws.project_client_now(cx);
        ws.handle_composer_action_in(Action::ToggleMenu(Menu::Model), w, cx);
    })
    .unwrap();
    settle(v, 0);
    assert!(rx.is_empty());
    run(v, &mut rx);
    assert!(rx.is_empty());
    v.update(|w, cx| {
        assert_eq!(cx.global::<Global>().0.tabs[0].draft, "intact");
        w.remove_window();
    });
}

fn settle(v: &mut VisualTestContext, ms: u64) {
    v.run_until_parked();
    v.executor().advance_clock(Duration::from_millis(ms));
    v.run_until_parked();
    v.refresh().unwrap();
    v.run_until_parked();
}

fn row(v: &mut VisualTestContext) -> gpui::Point<gpui::Pixels> {
    let p = v.debug_bounds("composer-model-star-1").unwrap().center();
    point(p.x + px(53.), p.y)
}

fn untouched(v: &mut VisualTestContext) {
    v.update(|w, cx| {
        let view = w.root::<WingsWorkspace>().flatten().unwrap();
        let ws = view.read(cx);
        let cp = &ws.workspace.composer;
        let p = &ws.live.project_cache.picker.prefs;
        assert!(
            cx.global::<Global>()
                .0
                .tabs
                .iter()
                .all(|t| t.chat.model.model == "alpha")
        );
        assert_eq!(cp.open_menu, Menu::Model);
        assert!(cp.model_picker.favorites.is_empty());
        assert_eq!(ws.live.project_cache.picker.prefs_revision, 0);
        assert!(p.presets.is_empty() && p.favorites.is_empty() && p.recent_models.is_empty());
    });
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Press {
    Body,
    Star,
    Chevron,
    Effort,
    Reopen,
    Tab,
    Return,
    Rebind,
}
fn retained(
    v: &mut VisualTestContext,
    rx: &mut UnboundedReceiver<Command>,
    press: Press,
    paint: bool,
) {
    let m = Modifiers::none();
    let p = match press {
        Press::Star => v.debug_bounds("composer-model-star-1").unwrap().center(),
        Press::Chevron => v.debug_bounds("composer-model-chevron-1").unwrap().center(),
        Press::Effort => {
            let p = row(v);
            v.simulate_mouse_move(p, None, m);
            settle(v, 100);
            v.debug_bounds("composer-model-sub-effort-0")
                .unwrap()
                .center()
        }
        _ => row(v),
    };
    v.simulate_mouse_down(p, MouseButton::Left, m);
    v.update(|w, cx| {
        w.root::<WingsWorkspace>()
            .flatten()
            .unwrap()
            .update(cx, |ws, cx| {
                if press == Press::Reopen {
                    for _ in 0..2 {
                        ws.handle_composer_action_in(Action::ToggleMenu(Menu::Model), w, cx);
                    }
                } else {
                    cx.update_global::<Global, _>(|g, _| match press {
                        Press::Tab | Press::Return => {
                            g.0.new_tab();
                            g.0.chat.model = g.0.default_model.clone();
                            g.0.tabs[1].draft = "intact".into();
                        }
                        Press::Rebind => g.0.tabs[0].binding += 1,
                        Press::Effort => catalog(&mut g.0, rx, "beta", "medium"),
                        _ => catalog(&mut g.0, rx, "delta", "low"),
                    });
                    ws.project_client_now(cx);
                    if press == Press::Return {
                        cx.update_global::<Global, _>(|g, _| g.0.select(0));
                        ws.project_client_now(cx);
                    }
                }
                cx.notify();
            });
        if !paint {
            w.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    position: p,
                    button: MouseButton::Left,
                    modifiers: m,
                    click_count: 1,
                }),
                cx,
            );
        }
    });
    if paint {
        settle(v, 0);
        v.simulate_mouse_up(p, MouseButton::Left, m);
    }
    settle(v, 0);
    untouched(v);
    assert!(rx.is_empty());
    v.simulate_click(p, m);
    settle(v, 0);
    v.update(|w, cx| {
        let view = w.root::<WingsWorkspace>().flatten().unwrap();
        let ws = view.read(cx);
        let p = &ws.live.project_cache.picker.prefs;
        let c = &cx.global::<Global>().0;
        match press {
            Press::Star => assert_eq!(p.favorites, ["nous::delta"]),
            Press::Effort => assert_eq!(p.presets["nous::beta"].effort.as_deref(), Some("medium")),
            Press::Reopen | Press::Tab | Press::Return | Press::Rebind => {
                assert_eq!(c.chat.model.model, "beta");
                assert!(
                    c.tabs
                        .iter()
                        .enumerate()
                        .all(|(i, t)| i == c.selected || t.chat.model.model == "alpha")
                );
            }
            _ => assert_eq!(c.chat.model.model, "delta"),
        }
    });
}

#[gpui::test]
fn replaced_controls_reject_retained_releases(cx: &mut gpui::TestAppContext) {
    for press in [
        Press::Tab,
        Press::Return,
        Press::Rebind,
        Press::Body,
        Press::Chevron,
        Press::Star,
        Press::Effort,
        Press::Reopen,
    ] {
        for paint in [false, true] {
            println!("{press:?}, repaint={paint}");
            picker(cx, |v, rx| retained(v, rx, press, paint));
        }
    }
}

#[gpui::test]
fn removed_search_target_needs_new_navigation(cx: &mut gpui::TestAppContext) {
    for (query, step) in [("a", true), ("ta", false)] {
        picker(cx, |v, rx| {
            v.simulate_input(query);
            if step {
                v.simulate_keystrokes("down");
            }
            settle(v, 0);
            v.update(|w, cx| {
                cx.update_global::<Global, _>(|g, _| catalog(&mut g.0, rx, "delta", "low"));
                w.root::<WingsWorkspace>()
                    .flatten()
                    .unwrap()
                    .update(cx, |ws, cx| ws.project_client_now(cx));
            });
            settle(v, 0);
            v.simulate_keystrokes("right shift-enter enter");
            settle(v, 0);
            untouched(v);
            assert!(v.debug_bounds("composer-model-row-submenu").is_none());
            v.simulate_keystrokes(if step {
                "down down enter"
            } else {
                "down enter"
            });
            settle(v, 0);
            v.update(|_, cx| assert_eq!(cx.global::<Global>().0.chat.model.model, "delta"));
        });
    }
}

#[gpui::test]
fn old_hover_cannot_open_in_new_menu_and_enabled_footer_closes(cx: &mut gpui::TestAppContext) {
    for theme in [Theme::dark(), Theme::light()] {
        picker(cx, |v, _| {
            let p = row(v);
            v.simulate_mouse_move(p, None, Modifiers::none());
            settle(v, 45);
            v.update(|w, cx| {
                w.root::<WingsWorkspace>()
                    .flatten()
                    .unwrap()
                    .update(cx, |ws, cx| {
                        ws.theme = theme;
                        for _ in 0..2 {
                            ws.handle_composer_action_in(Action::ToggleMenu(Menu::Model), w, cx);
                        }
                    })
            });
            settle(v, 10);
            v.simulate_mouse_move(p, None, Modifiers::none());
            settle(v, 99);
            assert!(v.debug_bounds("composer-model-row-submenu").is_none());
            settle(v, 1);
            assert!(v.debug_bounds("composer-model-row-submenu").is_some());
            v.update(|w, cx| {
                assert!(
                    w.root::<WingsWorkspace>()
                        .flatten()
                        .unwrap()
                        .read(cx)
                        .trigger_bounds
                        .model_search_focused(w, cx)
                )
            });
            for footer in [
                "composer-model-refresh",
                "composer-model-edit",
                "composer-model-add-custom",
                "composer-model-follow-default",
            ] {
                v.simulate_mouse_move(p, None, Modifiers::none());
                settle(v, 100);
                let q = v.debug_bounds(footer).unwrap().center();
                v.simulate_mouse_move(q, None, Modifiers::none());
                settle(v, 99);
                assert!(v.debug_bounds("composer-model-row-submenu").is_some());
                settle(v, 1);
                assert!(v.debug_bounds("composer-model-row-submenu").is_none());
            }
            untouched(v);
        });
    }
}

#[gpui::test]
fn held_effort_survives_matching_catalog_and_tracks_keyboard_focus(cx: &mut gpui::TestAppContext) {
    for theme in [Theme::dark(), Theme::light()] {
        picker(cx, |v, rx| {
            let hover = theme.floating_hover();
            v.update(|w, cx| {
                w.root::<WingsWorkspace>()
                    .flatten()
                    .unwrap()
                    .update(cx, |ws, cx| {
                        ws.theme = theme;
                        cx.notify();
                    })
            });
            v.simulate_keystrokes("down right down");
            settle(v, 0);
            let radio = v.debug_bounds("composer-model-sub-effort-0").unwrap();
            let filled = |v: &mut VisualTestContext| {
                v.update(|w, _| {
                    let bounds = radio.scale(w.scale_factor());
                    let painted = w.painted_quads();
                    let selected = painted
                        .iter()
                        .any(|q| q.bounds == bounds && q.background == hover.into());
                    println!("effort bounds={bounds:?} color={hover:?} painted={selected}");
                    selected
                })
            };
            assert!(filled(v));
            v.simulate_keystrokes("up");
            settle(v, 0);
            assert!(!filled(v));
            v.simulate_mouse_down(radio.center(), MouseButton::Left, Modifiers::none());
            v.update(|w, cx| {
                cx.update_global::<Global, _>(|g, _| catalog(&mut g.0, rx, "beta", "low"));
                w.root::<WingsWorkspace>()
                    .flatten()
                    .unwrap()
                    .update(cx, |ws, cx| ws.project_client_now(cx));
            });
            settle(v, 0);
            v.simulate_mouse_up(radio.center(), MouseButton::Left, Modifiers::none());
            settle(v, 0);
            v.update(|w, cx| {
                let view = w.root::<WingsWorkspace>().flatten().unwrap();
                let ws = view.read(cx);
                let prefs = &ws.live.project_cache.picker.prefs;
                assert_eq!(prefs.presets["nous::beta"].effort.as_deref(), Some("low"));
                assert_eq!(cx.global::<Global>().0.chat.model.model, "alpha");
            });
        });
    }
}

#[gpui::test]
fn removed_keyboard_child_returns_to_search(cx: &mut gpui::TestAppContext) {
    picker(cx, |v, rx| {
        v.simulate_input("ta");
        settle(v, 0);
        v.simulate_keystrokes("right down");
        settle(v, 0);
        assert!(v.debug_bounds("composer-model-sub-effort-0").is_some());
        v.update(|w, cx| {
            let view = w.root::<WingsWorkspace>().flatten().unwrap();
            let cp = &view.read(cx).workspace.composer;
            assert_eq!(cp.model_filter, "ta");
            assert_eq!(
                cp.model_picker.p2.open_submenu_key.as_deref(),
                Some("nous::beta")
            );
            cx.update_global::<Global, _>(|g, _| catalog(&mut g.0, rx, "delta", "low"));
            w.root::<WingsWorkspace>()
                .flatten()
                .unwrap()
                .update(cx, |ws, cx| ws.project_client_now(cx));
        });
        settle(v, 0);
        v.update(|w, cx| {
            let view = w.root::<WingsWorkspace>().flatten().unwrap();
            let cp = &view.read(cx).workspace.composer;
            assert_eq!(cp.model_picker.p2.open_submenu_key, None);
        });
        assert!(v.debug_bounds("composer-model-row-submenu").is_none());
        v.update(|w, cx| {
            assert!(
                w.root::<WingsWorkspace>()
                    .flatten()
                    .unwrap()
                    .read(cx)
                    .trigger_bounds
                    .model_search_focused(w, cx)
            )
        });
        v.simulate_keystrokes("enter");
        untouched(v);
        v.simulate_keystrokes("down enter");
        v.update(|_, cx| assert_eq!(cx.global::<Global>().0.chat.model.model, "delta"));
    });
}

#[gpui::test]
fn unprojected_catalog_does_not_accept_a_retired_row(cx: &mut gpui::TestAppContext) {
    picker(cx, |v, rx| {
        let p = row(v);
        v.simulate_mouse_down(p, MouseButton::Left, Modifiers::none());
        v.update(|_, cx| {
            cx.update_global::<Global, _>(|g, _| catalog(&mut g.0, rx, "delta", "low"))
        });
        v.simulate_mouse_up(p, MouseButton::Left, Modifiers::none());
        untouched(v);
        v.update(|w, cx| {
            w.root::<WingsWorkspace>()
                .flatten()
                .unwrap()
                .update(cx, |ws, cx| {
                    ws.project_client_now(cx);
                    cx.notify();
                })
        });
        settle(v, 0);
        let fresh = row(v);
        assert_eq!(fresh, p);
        v.simulate_click(fresh, Modifiers::none());
        v.update(|_, cx| assert_eq!(cx.global::<Global>().0.chat.model.model, "delta"));
    });
}

#[gpui::test]
fn enter_on_replaced_search_result_before_draw(cx: &mut gpui::TestAppContext) {
    picker(cx, |v, rx| {
        v.simulate_input("a");
        settle(v, 0);
        v.simulate_keystrokes("down");
        settle(v, 0);
        v.update(|w, cx| {
            cx.update_global::<Global, _>(|g, _| catalog(&mut g.0, rx, "delta", "low"));
            w.root::<WingsWorkspace>()
                .flatten()
                .unwrap()
                .update(cx, |ws, cx| ws.project_client_now(cx));
            w.dispatch_event(
                PlatformInput::KeyDown(gpui::KeyDownEvent {
                    keystroke: gpui::Keystroke {
                        key: "enter".into(),
                        key_char: None,
                        modifiers: Modifiers::none(),
                    },
                    is_held: false,
                    prefer_character_input: false,
                }),
                cx,
            );
        });
        settle(v, 0);
        untouched(v);
    });
}
