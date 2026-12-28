//! Exercise the same catalog reply, mounted picker and effect sink as a live workspace.
use gpui::{
    BorrowAppContext, Focusable, Modifiers, VisualTestContext, WindowHandle, point, px, size,
};
use serde_json::json;
use tokio::sync::mpsc::UnboundedReceiver;
use wings_composer::model::model_picker_usage::visible_picker_rows;
use wings_composer::model::{ComposerAction as Action, ComposerMenu as Menu, EffortLevel as Level};
use wings_protocol::api::{Command, Event};
use wings_protocol::core::Phase;

use crate::globals::{ProtocolClientGlobal as Global, register_globals};
use crate::live_client::refetch_tests::harness::synth_runtime;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

fn picker(
    cx: &mut gpui::TestAppContext,
    current: &str,
    session: bool,
    run: impl FnOnce(
        WindowHandle<WingsWorkspace>,
        &mut VisualTestContext,
        &mut UnboundedReceiver<Command>,
    ),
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
            let c = &mut g.0;
            c.phase = Phase::Online;
            c.load_models();
            let Command::Rpc { id, method, .. } = rx.try_recv().unwrap() else {
                panic!("catalog request")
            };
            assert_eq!(method, "model.options");
            let result = Ok(json!({
                "model":"alpha", "provider":"nous", "providers":[{
                    "slug":"nous", "name":"Sample",
                    "models":["alpha", "beta", "omega-fast", "omega", "atlas-900k", "atlas",
                        "dual", "dual-fast", "dual-900k", "absent", "omega-20261212"],
                    "featured_models":["alpha", "beta"], "capabilities":{
                        "omega":{"reasoning":false, "fast":false},
                        "omega-fast":{"reasoning":false, "fast":false},
                        "atlas":{"reasoning":false, "fast":false},
                        "dual":{"reasoning":true, "fast":false, "reasoning_efforts":["low"]},
                        "dual-900k":{"reasoning":true, "fast":false, "reasoning_efforts":["high"]}
                    }
                }, {
                    "slug":"other", "name":"Sample", "models":["omega-fast", "omega-900k"]
                }, {
                    "slug":"moa", "name":"Presets",
                    "models":["review", "review-fast", "review-900k", "review-20261212"]
                }]
            }));
            c.event(Event::Result { id, result });
            if !current.is_empty() {
                c.chat.model = c.default_model.clone();
                c.chat.model.model = current.into();
            }
            if session {
                c.chat.id = "session-a".into();
            }
            c.tabs[0].draft = "draft intact".into();
        });
        ws.project_client_now(cx);
        ws.handle_composer_action_in(Action::ToggleMenu(Menu::Model), w, cx);
    })
    .unwrap();
    v.run_until_parked();
    win.update(v, |ws, w, cx| {
        assert!(ws.trigger_bounds.model_search_focused(w, cx))
    })
    .unwrap();
    if session {
        let Command::Rpc { method, params, .. } = rx.try_recv().unwrap() else {
            panic!("session startup command")
        };
        assert_eq!(method, "session.control.read");
        assert_eq!(params["session_id"], "session-a");
    }
    assert!(
        rx.is_empty(),
        "unexpected request on open ({} commands)",
        rx.len()
    );
    run(win, v, &mut rx);
    v.run_until_parked();
    assert!(
        rx.is_empty(),
        "unexpected request after action ({} commands)",
        rx.len()
    );
    win.update(v, |ws, w, cx| {
        let c = &cx.global::<Global>().0;
        assert_eq!(c.tabs[c.selected].draft, "draft intact");
        if ws.workspace.composer.open_menu == Menu::None {
            assert!(ws.composer_input.focus_handle(cx).is_focused(w));
        } else {
            assert!(ws.trigger_bounds.model_search_focused(w, cx));
        }
    })
    .unwrap();
}

#[gpui::test]
fn search_folds_the_whole_family_in_provider_order(cx: &mut gpui::TestAppContext) {
    picker(cx, "dual-900k", false, |win, v, _| {
        let mut cp = win
            .read_with(v, |ws, _| ws.workspace.composer.clone())
            .unwrap();
        for (query, expected) in [
            ("OMEGA_fast", vec!["nous::omega", "other::omega-fast"]),
            ("atlas.900k", vec!["nous::atlas"]),
            ("omega-900k", vec!["other::omega-900k"]),
            ("dual-fast dual-900k Sample nous", vec!["nous::dual"]),
            ("900k dual-fast", vec![]),
            ("omega-20261212", vec![]),
            (
                "review",
                vec![
                    "moa::review",
                    "moa::review-fast",
                    "moa::review-900k",
                    "moa::review-20261212",
                ],
            ),
        ] {
            cp.model_filter = query.into();
            let keys: Vec<_> = visible_picker_rows(&cp)
                .into_iter()
                .map(|r| r.key)
                .collect();
            assert_eq!(keys, expected, "{query}");
        }
        cp.model_filter = "omega-fast".into();
        cp.model_provider_filter = Some("other".into());
        assert_eq!(
            cp.active_model_selection(),
            Some((Some("other".into()), "omega-fast".into()))
        );
        cp.model_provider_filter = None;
        cp.model_filter = "dual-fast".into();
        let rows = cp.filtered_models();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].is_selected);
        assert_eq!(rows[0].id, "dual");
        cp.model_picker.p2.edit_mode = true;
        assert_eq!(
            cp.active_picker_actions(),
            Some((
                Action::Picker(wings_composer::model::PickerAction::ToggleModelVisibility {
                    provider: "nous".into(),
                    id: "dual".into(),
                }),
                None
            ))
        );
        let p2 = &cp.model_picker.p2;
        assert_eq!(
            p2.options_for("nous::dual").declared_effort_choices(),
            [Level::High]
        );
        assert_eq!(
            p2.options_for("nous::absent").declared_effort_choices(),
            Level::ALL
        );
        assert!(
            p2.options_for("nous::atlas")
                .declared_effort_choices()
                .is_empty()
        );
        assert!(p2.options_for("nous::atlas").fast_variant_id.is_none());
        assert!(p2.options_for("nous::omega").context_variant_id.is_none());
    });
}

#[gpui::test]
fn negative_sibling_only_offers_real_fast_and_saves_on_the_family(cx: &mut gpui::TestAppContext) {
    picker(cx, "alpha", false, |win, v, _| {
        v.simulate_input("omega-fast");
        v.simulate_keystrokes("right");
        let thinking = v.debug_bounds("composer-model-sub-thinking").is_some();
        let effort = v.debug_bounds("composer-model-sub-effort-0").is_some();
        let fast = v.debug_bounds("composer-model-sub-fast").is_some();
        v.simulate_keystrokes("down enter left");
        win.read_with(v, |ws, cx| {
            let prefs = &ws.live.project_cache.picker.prefs;
            assert_eq!(cx.global::<Global>().0.chat.model.model, "alpha");
            assert_eq!(
                (thinking, effort, fast),
                (false, false, true),
                "{:?}",
                prefs.presets
            );
            assert_eq!(prefs.presets.len(), 1);
            let preset = &prefs.presets["nous::omega"];
            assert_eq!(preset.effort, None);
            assert_eq!(preset.service_tier.as_deref(), Some("priority"));
            assert_eq!(ws.workspace.composer.open_menu, Menu::Model);
        })
        .unwrap();
    });
}

fn unchanged(win: WindowHandle<WingsWorkspace>, v: &mut VisualTestContext) {
    win.read_with(v, |ws, cx| {
        let c = &cx.global::<Global>().0;
        let picker = &ws.live.project_cache.picker;
        assert_eq!(ws.workspace.composer.open_menu, Menu::None);
        assert!(!c.has_picked_model(&c.tabs[c.selected]));
        assert!(c.chat.model.model.is_empty());
        assert!(picker.prefs.recent_models.is_empty());
        assert!(picker.prefs.presets.is_empty());
        assert_eq!(picker.prefs_revision, 0);
    })
    .unwrap();
}

#[gpui::test]
fn idle_enter_does_not_pin_default(cx: &mut gpui::TestAppContext) {
    picker(cx, "", false, |win, v, _| {
        v.simulate_keystrokes("enter");
        unchanged(win, v);
    });
}

#[gpui::test]
fn current_click_does_not_pin_default(cx: &mut gpui::TestAppContext) {
    picker(cx, "", false, |win, v, _| {
        let star = v.debug_bounds("composer-model-star-0").unwrap().center();
        v.simulate_click(point(star.x + px(52.), star.y), Modifiers::none());
        unchanged(win, v);
    });
}

#[gpui::test]
fn shift_favorites_family_then_enter_picks_base(cx: &mut gpui::TestAppContext) {
    picker(cx, "", false, |win, v, _| {
        v.simulate_input("atlas-900k");
        v.simulate_keystrokes("shift-enter");
        win.read_with(v, |ws, cx| {
            assert_eq!(
                ws.live.project_cache.picker.prefs.favorites,
                ["nous::atlas"]
            );
            assert!(cx.global::<Global>().0.chat.model.model.is_empty());
            assert_eq!(ws.workspace.composer.open_menu, Menu::Model);
        })
        .unwrap();
        v.simulate_keystrokes("enter");
        win.read_with(v, |ws, cx| {
            let c = &cx.global::<Global>().0;
            assert_eq!(c.chat.model.model, "atlas");
            assert!(c.has_picked_model(&c.tabs[c.selected]));
            let recents = &ws.live.project_cache.picker.prefs.recent_models;
            assert_eq!(recents.len(), 1);
            assert_eq!(recents[0].key, "nous::atlas");
            assert_eq!(ws.workspace.composer.open_menu, Menu::None);
        })
        .unwrap();
    });
}

#[gpui::test]
fn confirm_search_on_selected_variant_keeps_exact_route(cx: &mut gpui::TestAppContext) {
    picker(cx, "dual-900k", true, |win, v, _| {
        v.simulate_input("dual-fast");
        v.simulate_keystrokes("enter");
        win.read_with(v, |ws, cx| {
            assert_eq!(cx.global::<Global>().0.chat.model.model, "dual-900k");
            assert_eq!(ws.workspace.composer.open_menu, Menu::None);
            assert!(ws.live.project_cache.picker.pending_model_picks.is_empty());
        })
        .unwrap();
    });
}

#[gpui::test]
fn keyboard_pick_then_confirm_targets_the_searched_family(cx: &mut gpui::TestAppContext) {
    picker(cx, "alpha", true, |win, v, rx| {
        v.simulate_input("atlas-900k");
        v.simulate_keystrokes("enter");
        let Command::Rpc { id, method, params } = rx.try_recv().unwrap() else {
            panic!("model switch")
        };
        assert_eq!(method, "session.mutate");
        assert_eq!(params["operation"], "model");
        assert_eq!(
            params["payload"],
            json!({"provider":"nous","model":"atlas"})
        );
        assert!(rx.is_empty());
        win.update(v, |ws, w, cx| {
            let result = Ok(json!({
                "session_id":"session-a", "status":"confirmation_required",
                "confirm":"synthetic", "confirm_message":"Large context"
            }));
            cx.update_global::<Global, _>(|g, _| g.0.event(Event::Result { id, result }));
            w.refresh();
            assert_eq!(cx.global::<Global>().0.chat.model.model, "alpha");
            assert!(ws.live.project_cache.picker.prefs.recent_models.is_empty());
        })
        .unwrap();
        v.run_until_parked();
        assert!(v.debug_bounds("model-switch-confirm").is_some());
        assert!(rx.is_empty());
        v.simulate_keystrokes("tab enter");
        let Command::Rpc { method, params, .. } = rx.try_recv().unwrap() else {
            panic!("confirmed switch")
        };
        assert_eq!(method, "session.mutate");
        // Closing the modal synchronizes the workspace once. Nothing here
        // may re-poll the model picker or issue a second mutation.
        let mut reads = std::collections::BTreeSet::new();
        while let Ok(cmd) = rx.try_recv() {
            let Command::Rpc { method, .. } = cmd else {
                panic!("unexpected command")
            };
            assert!(
                matches!(
                    method.as_str(),
                    "session.context_breakdown"
                        | "subagent.roster"
                        | "subagent.list"
                        | "process.list"
                        | "projects.tree"
                        | "inbox.list"
                ),
                "{method}"
            );
            assert!(reads.insert(method));
        }
        assert_eq!(params["session_id"], "session-a");
        assert_eq!(
            params["payload"],
            json!({"provider":"nous","model":"atlas","confirm":"synthetic"})
        );
    });
}

/// A complete, different session pair can stand in for the catalog pick. A
/// default on an empty draft is not a stand-in. Supply the resolved picker
/// pair explicitly at the projection boundary, not by changing the default.
#[gpui::test]
fn stand_in_requires_an_explicit_keyboard_pick(cx: &mut gpui::TestAppContext) {
    picker(cx, "beta", false, |win, v, _| {
        win.update(v, |ws, _, cx| {
            let c = &cx.global::<Global>().0;
            super::project_models_catalog(c, &c.default_model, &mut ws.live, &mut ws.workspace, 0);
            let cp = &ws.workspace.composer;
            assert_eq!(
                cp.active_picker_actions(),
                Some((Action::DismissMenu, None))
            );
            let mut moved = cp.clone();
            assert!(moved.apply_action(Action::MoveModelCursor(1)));
            assert!(moved.apply_action(Action::MoveModelCursor(-1)));
            assert_eq!(
                moved.active_model_selection(),
                Some((Some("nous".into()), "alpha".into()))
            );
            cx.notify();
        })
        .unwrap();
        v.run_until_parked();
        v.simulate_input("alpha");
        v.simulate_keystrokes("enter");
        win.read_with(v, |ws, cx| {
            assert_eq!(cx.global::<Global>().0.chat.model.model, "alpha");
            assert_eq!(ws.workspace.composer.open_menu, Menu::None);
        })
        .unwrap();
    });
}
