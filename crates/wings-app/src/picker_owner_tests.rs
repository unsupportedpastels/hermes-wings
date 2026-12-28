//! Two-window picker ownership, unprojected revision/binding validation, pre-paint
//! submenu focus, stand-in click vs keyboard parity, and same-update search commit tests.
use std::sync::mpsc;
use std::time::Duration;

use gpui::{
    BorrowAppContext, EntityInputHandler, Focusable, KeyDownEvent, Keystroke, Modifiers,
    MouseButton, MouseUpEvent, Pixels, PlatformInput, Point, TestAppContext, VisualTestContext,
    Window, WindowHandle, point, px, size,
};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedReceiver;
use wings_composer::model::{ComposerAction as CA, ComposerMenu as CM, PickerAction as PA};
use wings_protocol::api::{Command, Event};
use wings_protocol::core::{Client, Model, Phase};

use crate::globals::{ProtocolClientGlobal as G, register_globals};
use crate::live_client::refetch_tests::harness::synth_runtime;
use crate::live_project::live_project_glue::picker_usage_glue::{
    models_usage_and_pref_digest, project_models_catalog,
};
use crate::workspace::draft_store::DraftStoreGlobal;
use crate::workspace::workspace_panes::{PaneRenderCounts, take_pane_render_counts};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

#[path = "picker_scope_tests.rs"]
mod scope_tests;

fn cat_payload(second: &str) -> Value {
    json!({
        "model": "alpha",
        "provider": "nous",
        "providers": [{
            "slug": "nous",
            "name": "Nous",
            "models": ["alpha", second, "charlie", "coder"],
            "capabilities": {
                (second): {"reasoning": true, "fast": false, "reasoning_efforts": ["low", "high"]},
                "coder": {"reasoning": true, "fast": false, "reasoning_efforts": ["low", "high"]}
            }
        }]
    })
}

fn load_catalog(c: &mut Client, rx: &mut UnboundedReceiver<Command>, payload: Value) {
    c.load_models();
    let id = std::iter::from_fn(|| rx.try_recv().ok())
        .find_map(|cmd| match cmd {
            Command::Rpc { id, method, .. } if method == "model.options" => Some(id),
            _ => None,
        })
        .expect("model.options rpc");
    c.event(Event::Result {
        id,
        result: Ok(payload),
    });
}

fn drain_rpcs(rx: &mut UnboundedReceiver<Command>) -> Vec<(u64, String, Value)> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|cmd| match cmd {
            Command::Rpc { id, method, params } => Some((id, method, params)),
            _ => None,
        })
        .collect()
}

fn settle(v: &mut VisualTestContext, ms: u64) {
    if ms > 0 {
        v.background_executor
            .advance_clock(Duration::from_millis(ms));
    }
    v.run_until_parked();
}

fn row_body(v: &mut VisualTestContext, idx: usize) -> Point<Pixels> {
    const STARS: [&str; 4] = [
        "composer-model-star-0",
        "composer-model-star-1",
        "composer-model-star-2",
        "composer-model-star-3",
    ];
    let star = v
        .debug_bounds(STARS[idx])
        .expect("row star bounds")
        .center();
    point(star.x + px(56.), star.y)
}

fn press_raw(w: &mut Window, cx: &mut gpui::App, spec: &str) {
    let os = cx.platform_info().os;
    let ks = Keystroke::parse_with_os(spec, os).expect("valid keystroke");
    w.dispatch_event(
        PlatformInput::KeyDown(KeyDownEvent {
            keystroke: ks,
            is_held: false,
            prefer_character_input: false,
        }),
        cx,
    );
}

fn left_up(w: &mut Window, position: Point<Pixels>, cx: &mut gpui::App) {
    w.dispatch_event(
        PlatformInput::MouseUp(MouseUpEvent {
            position,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
            click_count: 1,
        }),
        cx,
    );
}

struct Rig {
    win: WindowHandle<WingsWorkspace>,
    v: VisualTestContext,
    rx: UnboundedReceiver<Command>,
    _tx: mpsc::Sender<Event>,
    _wake: crate::runtime::Wake,
}

impl Rig {
    fn open(cx: &mut TestAppContext, second: &str) -> Self {
        install_test_guards();
        let (handle, mut rx, tx, wake) = synth_runtime();
        let opts = RuntimeOptions::default();
        cx.update(|cx| {
            register_globals(cx, opts.clone(), Some(handle));
            cx.set_global(DraftStoreGlobal::default());
        });
        let win = cx.open_window(size(px(1440.), px(900.)), |w, cx| {
            WingsWorkspace::new_for_options(opts, w, cx)
        });
        let mut v = VisualTestContext::from_window(win.into(), cx);
        win.update(&mut v, |ws, w, cx| {
            ws.connection_mode = ConnectionMode::Connected;
            cx.update_global::<G, _>(|g, _| {
                g.0.phase = Phase::Online;
                load_catalog(&mut g.0, &mut rx, cat_payload(second));
                g.0.tabs[0].chat.model = g.0.default_model.clone();
                g.0.tabs[0].draft = "draft A".into();
            });
            ws.project_client_now(cx);
            ws.handle_composer_action_in(CA::ToggleMenu(CM::Model), w, cx);
        })
        .unwrap();
        settle(&mut v, 0);
        let _ = drain_rpcs(&mut rx);
        Self {
            win,
            v,
            rx,
            _tx: tx,
            _wake: wake,
        }
    }

    fn press(&mut self, spec: &str) {
        let os = self.v.update(|_, cx| cx.platform_info().os);
        let ks = Keystroke::parse_with_os(spec, os).expect("keystroke");
        self.v.dispatch_keystroke(self.win.into(), ks);
        settle(&mut self.v, 0);
    }

    fn close(mut self) {
        let _ = self.win.update(&mut self.v, |_, w, _| w.remove_window());
    }

    fn tab0_model(&self) -> String {
        self.win
            .read_with(&self.v, |_, cx| {
                cx.global::<G>().0.tabs[0].chat.model.model.clone()
            })
            .unwrap()
    }
}

type TwoWin = (
    WindowHandle<WingsWorkspace>,
    VisualTestContext,
    WindowHandle<WingsWorkspace>,
    VisualTestContext,
    UnboundedReceiver<Command>,
    (mpsc::Sender<Event>, crate::runtime::Wake),
);

fn open_two_windows(cx: &mut TestAppContext, sessions: Option<(&str, &str)>) -> TwoWin {
    install_test_guards();
    let (handle, mut rx, tx, wake) = synth_runtime();
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), Some(handle));
        cx.set_global(DraftStoreGlobal::default());
    });
    let win1 = cx.open_window(size(px(1440.), px(900.)), |w, cx| {
        WingsWorkspace::new_for_options(opts.clone(), w, cx)
    });
    let mut v1 = VisualTestContext::from_window(win1.into(), cx);
    win1.update(&mut v1, |ws, w, cx| {
        ws.connection_mode = ConnectionMode::Connected;
        cx.update_global::<G, _>(|g, _| {
            g.0.phase = Phase::Online;
            load_catalog(&mut g.0, &mut rx, cat_payload("beta"));
            g.0.tabs[0].chat.model = g.0.default_model.clone();
            g.0.tabs[0].draft = "draft A".into();
            if let Some((s0, _)) = sessions {
                g.0.tabs[0].chat.id = s0.into();
            }
        });
        let first = cx.global::<G>().0.tabs[0].view_id;
        crate::window_tabs::claim(first, cx);
        ws.project_client_now(cx);
        w.focus(&ws.composer_input.focus_handle(cx), cx);
    })
    .unwrap();
    settle(&mut v1, 0);

    let win2 = cx.open_window(size(px(1440.), px(900.)), |w, cx| {
        let mut ws = WingsWorkspace::new_for_options(opts, w, cx);
        ws.connection_mode = ConnectionMode::Connected;
        let first = cx.global::<G>().0.tabs[0].view_id;
        let second = cx.update_global::<G, _>(|g, _| {
            g.0.new_tab();
            g.0.tabs[1].chat.model = g.0.default_model.clone();
            g.0.tabs[1].draft = "draft B".into();
            if let Some((_, s1)) = sessions {
                g.0.tabs[1].chat.id = s1.into();
            }
            g.0.select(1);
            g.0.tabs[1].view_id
        });
        crate::window_tabs::claim(second, cx);
        crate::window_tabs::show_apart(&mut ws, Some(first), w, cx);
        w.focus(&ws.composer_input.focus_handle(cx), cx);
        ws
    });
    let mut v2 = VisualTestContext::from_window(win2.into(), cx);
    settle(&mut v2, 0);
    settle(&mut v1, 0);
    let _ = drain_rpcs(&mut rx);
    (win1, v1, win2, v2, rx, (tx, wake))
}

#[gpui::test]
fn two_window_pinned_click_and_keyboard_target_displayed_tab_only(cx: &mut TestAppContext) {
    let (win1, mut v1, win2, mut v2, mut rx, _keep) = open_two_windows(cx, None);
    let (v0_id, v1_id) = win1
        .read_with(&v1, |_, cx| {
            let c = &cx.global::<G>().0;
            assert_eq!(c.selected, 0);
            (c.tabs[0].view_id, c.tabs[1].view_id)
        })
        .unwrap();

    // 1. Click beta in pinned win2 while g.0.selected == 0 (win1).
    win2.update(&mut v2, |ws, w, cx| {
        ws.handle_composer_action_in(CA::ToggleMenu(CM::Model), w, cx);
    })
    .unwrap();
    settle(&mut v2, 0);
    let beta = row_body(&mut v2, 1);
    v2.simulate_click(beta, Modifiers::none());
    settle(&mut v2, 0);
    settle(&mut v1, 0);
    assert!(drain_rpcs(&mut rx).is_empty());

    win2.read_with(&v2, |ws, cx| {
        let c = &cx.global::<G>().0;
        assert_eq!(c.selected, 0);
        assert_eq!(c.tabs[0].chat.model.model, "alpha");
        assert_eq!(c.tabs[1].chat.model.model, "beta");
        assert_eq!(c.tabs[0].draft, "draft A");
        assert_eq!(c.tabs[1].draft, "draft B");
        assert_eq!(ws.live.last_timeline_rev.map(|(v, _, _)| v), Some(v1_id));
        assert_eq!(ws.workspace.composer.model_id, "beta");
        assert_eq!(ws.workspace.composer.text, "draft B");
        assert_eq!(ws.workspace.composer.open_menu, CM::None);
    })
    .unwrap();
    assert!(
        win2.update(&mut v2, |ws, w, cx| {
            ws.composer_input.read(cx).focus_handle(cx).is_focused(w)
        })
        .unwrap()
    );
    win1.read_with(&v1, |ws, _| {
        assert_eq!(ws.live.last_timeline_rev.map(|(v, _, _)| v), Some(v0_id));
        assert_eq!(ws.workspace.composer.model_id, "alpha");
        assert_eq!(ws.workspace.composer.text, "draft A");
    })
    .unwrap();

    // 2. FollowDefaultModel in win2 clears tab 1 only and updates win2's can_follow_default.
    win2.update(&mut v2, |ws, w, cx| {
        ws.handle_composer_action_in(CA::ToggleMenu(CM::Model), w, cx);
        assert!(ws.workspace.composer.model_picker.p2.can_follow_default);
        ws.handle_composer_action_in(CA::Picker(PA::FollowDefaultModel), w, cx);
    })
    .unwrap();
    settle(&mut v2, 0);
    win2.read_with(&v2, |ws, cx| {
        let c = &cx.global::<G>().0;
        assert_eq!(c.selected, 0);
        assert_eq!(c.tabs[0].chat.model.model, "alpha");
        assert_eq!(c.tabs[1].chat.model.model, "");
        assert!(!ws.workspace.composer.model_picker.p2.can_follow_default);
        assert_eq!(ws.live.last_timeline_rev.map(|(v, _, _)| v), Some(v1_id));
    })
    .unwrap();

    // 3. Keyboard Down+Enter in win2 (even after live_draft cleared, relying on last_timeline_rev).
    win2.update(&mut v2, |ws, w, cx| {
        ws.live_draft = None;
        cx.update_global::<G, _>(|g, _| g.0.tabs[1].chat.model = g.0.default_model.clone());
        crate::project_rpcs_ext::reproject(ws, cx);
        ws.handle_composer_action_in(CA::ToggleMenu(CM::Model), w, cx);
    })
    .unwrap();
    settle(&mut v2, 0);
    let os = v2.update(|_, cx| cx.platform_info().os);
    for k in ["down", "enter"] {
        v2.dispatch_keystroke(win2.into(), Keystroke::parse_with_os(k, os).unwrap());
        settle(&mut v2, 0);
    }
    win2.read_with(&v2, |ws, cx| {
        let c = &cx.global::<G>().0;
        assert_eq!(c.selected, 0);
        assert_eq!(c.tabs[0].chat.model.model, "alpha");
        assert_eq!(c.tabs[1].chat.model.model, "beta");
        assert_eq!(ws.live.last_timeline_rev.map(|(v, _, _)| v), Some(v1_id));
        assert_eq!(ws.workspace.composer.text, "draft B");
    })
    .unwrap();

    // 4. Direct project_models_catalog / digest read pinned tab 1 while c.selected == 0.
    win2.update(&mut v2, |ws, _, cx| {
        let active = Model {
            provider: "nous".into(),
            model: "charlie".into(),
        };
        project_models_catalog(
            &cx.global::<G>().0,
            &active,
            &mut ws.live,
            &mut ws.workspace,
            0,
        );
        assert!(ws.workspace.composer.model_picker.p2.current_is_stand_in);
        let d1 = models_usage_and_pref_digest(&cx.global::<G>().0, &ws.live);
        cx.update_global::<G, _>(|g, _| g.0.tabs[1].binding += 1);
        let d2 = models_usage_and_pref_digest(&cx.global::<G>().0, &ws.live);
        assert_ne!(d1, d2, "digest must reflect pinned tab 1 binding");
    })
    .unwrap();

    let _ = win2.update(&mut v2, |_, w, _| w.remove_window());
    let _ = win1.update(&mut v1, |_, w, _| w.remove_window());
}

#[gpui::test]
fn two_window_pinned_session_model_and_next_submit_and_closed_tab(cx: &mut TestAppContext) {
    let (win1, mut v1, win2, mut v2, mut rx, _keep) =
        open_two_windows(cx, Some(("sess-1", "sess-2")));

    // Open picker in win2, unprojected catalog update on shared slot 0 rejects click & Enter.
    win2.update(&mut v2, |ws, w, cx| {
        ws.handle_composer_action_in(CA::ToggleMenu(CM::Model), w, cx);
    })
    .unwrap();
    settle(&mut v2, 0);
    let beta = row_body(&mut v2, 1);
    v2.simulate_mouse_down(beta, MouseButton::Left, Modifiers::none());
    v2.update(|w, cx| {
        cx.update_global::<G, _>(|g, _| load_catalog(&mut g.0, &mut rx, cat_payload("delta")));
        left_up(w, beta, cx);
        press_raw(w, cx, "down");
        press_raw(w, cx, "enter");
    });
    settle(&mut v2, 0);
    assert!(drain_rpcs(&mut rx).is_empty());

    // Reproject win2 (keeps win1 selected == 0) -> fresh click selects delta on sess-2.
    win2.update(&mut v2, |ws, _, cx| {
        crate::project_rpcs_ext::reproject(ws, cx);
        cx.notify();
    })
    .unwrap();
    settle(&mut v2, 0);
    // Catalog order: alpha(0), delta(1), charlie(2), coder(3).
    let delta = row_body(&mut v2, 1);
    v2.simulate_click(delta, Modifiers::none());
    settle(&mut v2, 0);
    let rpcs = drain_rpcs(&mut rx);
    assert!(rpcs.iter().any(|(_, m, p)| {
        m == "session.mutate"
            && p["session_id"] == "sess-2"
            && p["operation"] == "model"
            && p["payload"] == json!({"provider": "nous", "model": "delta"})
    }));
    assert!(rpcs.iter().all(|(_, _, p)| p["session_id"] != "sess-1"));

    // Next intentional submit from win2 sends draft B to sess-2, never sess-1.
    win2.update(&mut v2, |ws, w, cx| {
        assert_eq!(ws.workspace.composer.text, "draft B");
        ws.handle_composer_action_in(CA::Submit, w, cx);
    })
    .unwrap();
    settle(&mut v2, 0);
    let subs = drain_rpcs(&mut rx);
    assert!(
        subs.iter()
            .any(|(_, m, p)| m == "prompt.submit" && p["session_id"] == "sess-2")
    );
    assert!(subs.iter().all(|(_, _, p)| p["session_id"] != "sess-1"));
    win1.read_with(&v1, |ws, cx| {
        assert_eq!(cx.global::<G>().0.selected, 0);
        assert_eq!(ws.workspace.composer.text, "draft A");
    })
    .unwrap();

    // Closing pinned tab 1 while picker is open blocks clicks/Enter from hitting tab 0.
    win2.update(&mut v2, |ws, w, cx| {
        ws.handle_composer_action_in(CA::ToggleMenu(CM::Model), w, cx);
    })
    .unwrap();
    settle(&mut v2, 0);
    let pos = row_body(&mut v2, 1);
    v2.update(|w, cx| {
        cx.update_global::<G, _>(|g, _| {
            g.0.tabs.remove(1);
        });
        w.dispatch_event(
            PlatformInput::MouseDown(gpui::MouseDownEvent {
                position: pos,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        left_up(w, pos, cx);
        press_raw(w, cx, "enter");
    });
    settle(&mut v2, 0);
    assert!(drain_rpcs(&mut rx).is_empty());
    assert_eq!(
        win1.read_with(&v1, |_, cx| cx.global::<G>().0.tabs[0]
            .chat
            .model
            .model
            .clone())
            .unwrap(),
        "alpha"
    );

    let _ = win2.update(&mut v2, |_, w, _| w.remove_window());
    let _ = win1.update(&mut v1, |_, w, _| w.remove_window());
}

#[gpui::test]
fn unprojected_catalog_and_binding_block_keyboard_but_allow_escape(cx: &mut TestAppContext) {
    let mut r = Rig::open(cx, "beta");
    r.press("down");

    // Unprojected catalog revision bump rejects Enter, Shift+Enter, Right, Down and root fallback.
    let _ = take_pane_render_counts();
    let (open_mid, foc_mid, cursor_mid) = r.v.update(|w, cx| {
        cx.update_global::<G, _>(|g, _| load_catalog(&mut g.0, &mut r.rx, cat_payload("delta")));
        let root = w.root::<WingsWorkspace>().flatten().unwrap();
        let before_cur = root.read(cx).workspace.composer.model_cursor;
        press_raw(w, cx, "down");
        press_raw(w, cx, "shift-enter");
        press_raw(w, cx, "right");
        press_raw(w, cx, "enter");
        root.update(cx, |ws, cx| {
            ws.handle_composer_action_in(CA::SelectActiveModel, w, cx);
            ws.handle_composer_action_in(CA::Picker(PA::ToggleActiveFavorite), w, cx);
            ws.handle_composer_action_in(CA::Picker(PA::OpenActiveSubmenu), w, cx);
            ws.handle_composer_action_in(CA::Picker(PA::FollowDefaultModel), w, cx);
        });
        let ws = root.read(cx);
        assert_eq!(ws.workspace.composer.model_cursor, before_cur);
        (
            ws.workspace.composer.open_menu,
            ws.trigger_bounds.model_search_focused(w, cx),
            ws.workspace.composer.model_cursor,
        )
    });
    assert_eq!(open_mid, CM::Model);
    assert!(foc_mid);
    assert_eq!(cursor_mid, Some(1));
    assert_eq!(take_pane_render_counts(), PaneRenderCounts::ZERO);
    settle(&mut r.v, 0);
    r.win
        .read_with(&r.v, |ws, cx| {
            assert_eq!(cx.global::<G>().0.tabs[0].chat.model.model, "alpha");
            assert!(ws.workspace.composer.model_picker.favorites.is_empty());
            assert_eq!(ws.workspace.composer.model_picker.p2.open_submenu_key, None);
            assert_eq!(ws.live.project_cache.picker.prefs_revision, 0);
        })
        .unwrap();
    assert!(drain_rpcs(&mut r.rx).is_empty());

    // Escape still dismisses while catalog is stale.
    r.v.update(|w, cx| press_raw(w, cx, "escape"));
    settle(&mut r.v, 0);
    assert_eq!(
        r.win
            .read_with(&r.v, |ws, _| ws.workspace.composer.open_menu)
            .unwrap(),
        CM::None
    );

    // Reproject, reopen, bump binding unprojected -> rejects Enter/Shift+Enter/Right/click/FollowDefault.
    r.win
        .update(&mut r.v, |ws, w, cx| {
            ws.project_client_now(cx);
            ws.handle_composer_action_in(CA::ToggleMenu(CM::Model), w, cx);
        })
        .unwrap();
    settle(&mut r.v, 0);
    r.press("down");
    let pos = row_body(&mut r.v, 1);
    r.v.simulate_mouse_down(pos, MouseButton::Left, Modifiers::none());
    r.v.update(|w, cx| {
        cx.update_global::<G, _>(|g, _| g.0.tabs[0].binding += 1);
        left_up(w, pos, cx);
        press_raw(w, cx, "shift-enter");
        press_raw(w, cx, "right");
        press_raw(w, cx, "enter");
        let root = w.root::<WingsWorkspace>().flatten().unwrap();
        root.update(cx, |ws, cx| {
            ws.handle_composer_action_in(CA::Picker(PA::FollowDefaultModel), w, cx);
        });
    });
    settle(&mut r.v, 0);
    r.win
        .read_with(&r.v, |ws, cx| {
            assert_eq!(cx.global::<G>().0.tabs[0].chat.model.model, "alpha");
            assert!(ws.workspace.composer.model_picker.favorites.is_empty());
            assert_eq!(ws.workspace.composer.model_picker.p2.open_submenu_key, None);
            assert_eq!(ws.workspace.composer.open_menu, CM::Model);
        })
        .unwrap();

    // After reproject, fresh Down+Enter selects the new target.
    r.win
        .update(&mut r.v, |ws, _, cx| {
            ws.project_client_now(cx);
            cx.notify();
        })
        .unwrap();
    settle(&mut r.v, 0);
    r.press("down");
    r.press("enter");
    assert_eq!(r.tab0_model(), "delta");
    r.close();
}

#[gpui::test]
fn prepaint_right_on_removed_row_keeps_search_focus_and_down_works(cx: &mut TestAppContext) {
    let mut r = Rig::open(cx, "beta");
    r.press("down");
    let (sub_imm, foc_imm, cursor_after_down, model_imm) = r.v.update(|w, cx| {
        let root = w.root::<WingsWorkspace>().flatten().unwrap();
        root.update(cx, |ws, cx| {
            cx.update_global::<G, _>(|g, _| {
                load_catalog(&mut g.0, &mut r.rx, cat_payload("delta"))
            });
            ws.project_client_now(cx);
        });
        press_raw(w, cx, "right");
        let (sub, foc) = {
            let ws = root.read(cx);
            (
                ws.workspace
                    .composer
                    .model_picker
                    .p2
                    .open_submenu_key
                    .clone(),
                ws.trigger_bounds.model_search_focused(w, cx),
            )
        };
        press_raw(w, cx, "down");
        let cur = root.read(cx).workspace.composer.model_cursor;
        let model = cx.global::<G>().0.tabs[0].chat.model.model.clone();
        (sub, foc, cur, model)
    });
    assert_eq!(sub_imm, None);
    assert!(foc_imm, "pre-paint Right stole focus from search");
    assert_ne!(
        cursor_after_down,
        Some(1),
        "Down was dropped after pre-paint Right"
    );
    assert_eq!(model_imm, "alpha");

    // After paint, Right on a valid row opens its submenu and takes keyboard focus.
    settle(&mut r.v, 0);
    r.press("down"); // delta
    r.press("down"); // charlie
    r.press("down"); // coder (has capabilities)
    r.press("right");
    r.win
        .update(&mut r.v, |ws, w, cx| {
            assert_eq!(
                ws.workspace
                    .composer
                    .model_picker
                    .p2
                    .open_submenu_key
                    .as_deref(),
                Some("nous::coder")
            );
            assert!(!ws.trigger_bounds.model_search_focused(w, cx));
        })
        .unwrap();
    r.close();
}

#[gpui::test]
fn stand_in_click_selects_keyboard_idle_dismisses_and_case_matches(cx: &mut TestAppContext) {
    let mut r = Rig::open(cx, "beta");

    // Non-stand-in click on checked alpha dismisses without mutating or sending.
    let alpha_pos = row_body(&mut r.v, 0);
    r.v.simulate_click(alpha_pos, Modifiers::none());
    settle(&mut r.v, 0);
    r.win
        .read_with(&r.v, |ws, cx| {
            assert_eq!(ws.workspace.composer.open_menu, CM::None);
            assert_eq!(cx.global::<G>().0.tabs[0].chat.model.model, "alpha");
            assert_eq!(ws.live.project_cache.picker.prefs_revision, 0);
        })
        .unwrap();

    // Inject stand-in: stored nous::alpha, active nous::beta.
    let inject = |r: &mut Rig, stored: Model, active: Model| {
        r.win
            .update(&mut r.v, |ws, w, cx| {
                cx.update_global::<G, _>(|g, _| g.0.tabs[0].chat.model = stored);
                if ws.workspace.composer.open_menu != CM::Model {
                    ws.handle_composer_action_in(CA::ToggleMenu(CM::Model), w, cx);
                }
                let c = &cx.global::<G>().0;
                project_models_catalog(c, &active, &mut ws.live, &mut ws.workspace, 0);
                cx.notify();
            })
            .unwrap();
        settle(&mut r.v, 0);
    };
    let m = |p: &str, id: &str| Model {
        provider: p.into(),
        model: id.into(),
    };

    let stand = |r: &Rig| {
        r.win
            .read_with(&r.v, |ws, _| {
                ws.workspace.composer.model_picker.p2.current_is_stand_in
            })
            .unwrap()
    };
    // Case-differing provider is NOT a stand-in; different provider IS a stand-in.
    inject(&mut r, m("Nous", "alpha"), m("nous", "alpha"));
    assert!(!stand(&r));
    inject(&mut r, m("openrouter", "alpha"), m("nous", "alpha"));
    assert!(stand(&r));

    // Idle Enter on stand-in beta dismisses (Desktop model-catalog-menu.tsx:614).
    inject(&mut r, m("nous", "alpha"), m("nous", "beta"));
    r.press("enter");
    assert_eq!(r.tab0_model(), "alpha");

    // Direct click on checked stand-in beta selects beta (Desktop model-catalog-menu.tsx:1164).
    inject(&mut r, m("nous", "alpha"), m("nous", "beta"));
    let beta_pos = row_body(&mut r.v, 1);
    r.v.simulate_click(beta_pos, Modifiers::none());
    settle(&mut r.v, 0);
    r.win
        .read_with(&r.v, |ws, cx| {
            assert_eq!(ws.workspace.composer.open_menu, CM::None);
            assert_eq!(cx.global::<G>().0.tabs[0].chat.model.model, "beta");
        })
        .unwrap();

    // Explicit Down+Up+Enter on stand-in selects beta (Desktop model-catalog-menu.tsx:614).
    inject(&mut r, m("nous", "alpha"), m("nous", "beta"));
    r.press("down");
    r.press("up");
    r.press("enter");
    assert_eq!(r.tab0_model(), "beta");
    r.close();
}

#[gpui::test]
fn same_update_search_commit_blocks_stale_enter_shift_enter_and_right(cx: &mut TestAppContext) {
    let mut r = Rig::open(cx, "beta");
    let search = r
        .win
        .read_with(&r.v, |ws, _| {
            ws.trigger_bounds.model_search_input().unwrap()
        })
        .unwrap();

    // Mark "co" and settle so model_filter == "co" (active row "coder").
    r.v.update(|w, cx| {
        w.focus(&search.focus_handle(cx), cx);
        search.update(cx, |i, cx| {
            i.replace_and_mark_text_in_range(None, "co", Some(2..2), w, cx);
        });
    });
    settle(&mut r.v, 0);

    // Same update: commit "beta" (before Changed flushes) + Shift+Enter + Right + Enter.
    let (open_imm, foc_imm) = r.v.update(|w, cx| {
        search.update(cx, |i, cx| {
            i.replace_text_in_range(None, "beta", w, cx);
            assert_eq!(i.text(), "beta");
            assert_eq!(i.marked_range(), None);
        });
        press_raw(w, cx, "shift-enter");
        press_raw(w, cx, "right");
        press_raw(w, cx, "enter");
        let root = w.root::<WingsWorkspace>().flatten().unwrap();
        let ws = root.read(cx);
        (
            ws.workspace.composer.open_menu,
            ws.trigger_bounds.model_search_focused(w, cx),
        )
    });
    assert_eq!(open_imm, CM::Model);
    assert!(foc_imm);
    settle(&mut r.v, 0);
    r.win
        .read_with(&r.v, |ws, cx| {
            assert_eq!(cx.global::<G>().0.tabs[0].chat.model.model, "alpha");
            assert_eq!(ws.workspace.composer.model_filter, "beta");
            assert!(ws.workspace.composer.model_picker.favorites.is_empty());
            assert_eq!(ws.workspace.composer.model_picker.p2.open_submenu_key, None);
        })
        .unwrap();

    // Fresh Enter after Changed settled selects beta.
    r.press("enter");
    r.win
        .read_with(&r.v, |ws, cx| {
            assert_eq!(cx.global::<G>().0.tabs[0].chat.model.model, "beta");
            assert_eq!(ws.workspace.composer.open_menu, CM::None);
        })
        .unwrap();

    // Escape during a same-update commit still dismisses the menu.
    r.win
        .update(&mut r.v, |ws, w, cx| {
            ws.handle_composer_action_in(CA::ToggleMenu(CM::Model), w, cx);
        })
        .unwrap();
    settle(&mut r.v, 0);
    r.v.update(|w, cx| {
        w.focus(&search.focus_handle(cx), cx);
        search.update(cx, |i, cx| {
            i.replace_text_in_range(None, "co", w, cx);
        });
        press_raw(w, cx, "escape");
    });
    settle(&mut r.v, 0);
    assert_eq!(
        r.win
            .read_with(&r.v, |ws, _| ws.workspace.composer.open_menu)
            .unwrap(),
        CM::None
    );
    r.close();
}

#[gpui::test]
fn select_composer_model_in_rejects_stale_binding_without_session(cx: &mut TestAppContext) {
    let mut r = Rig::open(cx, "beta");
    r.win
        .update(&mut r.v, |ws, w, cx| {
            // Direct call after binding bump (even with session cleared) uses select_model_for_view_with_binding.
            ws.workspace.composer.open_menu = CM::None;
            cx.update_global::<G, _>(|g, _| g.0.tabs[0].binding += 1);
            let _ = super::select_composer_model_in(
                ws,
                Some("nous".into()),
                "beta".into(),
                Some(w),
                cx,
            );
            assert_eq!(cx.global::<G>().0.tabs[0].chat.model.model, "alpha");
        })
        .unwrap();
    r.close();
}
