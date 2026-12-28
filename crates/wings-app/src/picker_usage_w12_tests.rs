//! Regression tests for model-picker state, routing, and preset synchronization.

use std::collections::BTreeSet;

use gpui::{BorrowAppContext, VisualTestContext};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_composer::model::{ComposerAction as CA, ComposerMenu, PickerAction, RowPresetPatch};
use wings_protocol::api::{Command, Event};
use wings_protocol::core::{CatalogProvider, Client, Model, Phase, Tab};
use wings_shell::model::NavDestination;

use super::{
    PickerPrefs, effective_visible_keys, handle_picker_action, handle_picker_action_in,
    on_model_picker_open, project_models_catalog, provider_reconnect_route, sync_picker_lifecycle,
    working_visible_keys,
};
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::live_project_rows::project_models_and_effort;
use crate::prefs::SharedUiPrefs;
use crate::workspace::{ConnectionMode as CM, WingsWorkspace as Ws};
use crate::{RuntimeOptions, install_test_guards};

fn prov(slug: &str, name: &str, models: &[&str]) -> CatalogProvider {
    CatalogProvider {
        slug: slug.into(),
        name: name.into(),
        models: models.iter().map(|s| (*s).into()).collect(),
        ..CatalogProvider::default()
    }
}

fn mdl(provider: &str, model: &str) -> Model {
    Model {
        provider: provider.into(),
        model: model.into(),
    }
}

fn drain_rpcs(rx: &mut UnboundedReceiver<Command>) -> Vec<(u64, String, Value)> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd {
            out.push((id, method, params));
        }
    }
    out
}

fn open_window(cx: &mut gpui::TestAppContext) -> (gpui::WindowHandle<Ws>, VisualTestContext) {
    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let win = cx
        .add_window(|_, cx| Ws::from_loaded(LoadedWorkspace::empty(None), CM::Connected, opts, cx));
    let vcx = VisualTestContext::from_window(win.into(), cx);
    (win, vcx)
}

fn seed_shared_prefs(ws: &mut Ws, entries: &[(&str, &str)]) {
    let mut shared = SharedUiPrefs::new();
    for &(k, v) in entries {
        ws.secondary
            .shared_prefs
            .set_entry(k.to_owned(), Some(v.to_owned()));
        shared.insert(k.to_owned(), v.to_owned());
    }
    ws.live
        .project_cache
        .picker
        .set_prefs_for_test(PickerPrefs::from_shared(&shared));
}

#[gpui::test]
fn k3_working_visible_keys_preserves_hide_all_sentinels_across_edit(cx: &mut gpui::TestAppContext) {
    let (win, mut vcx) = open_window(cx);
    win.update(&mut vcx, |ws, _, cx| {
        let (tx, _rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        client.model_catalog = vec![
            prov("gw-a", "Gateway", &["shared"]),
            prov("gw-b", "Gateway", &["shared"]),
        ];
        seed_shared_prefs(
            ws,
            &[(
                "hermes.desktop.visible-models",
                r#"["GW-A::","gw-b::shared"]"#,
            )],
        );
        project_models_catalog(
            &client,
            &Model::default(),
            &mut ws.live,
            &mut ws.workspace,
            0,
        );
        let working =
            working_visible_keys(&ws.live.project_cache.picker.prefs, &client.model_catalog);
        assert_eq!(
            working,
            BTreeSet::from(["gw-a::".into(), "gw-b::shared".into()])
        );
        assert_eq!(ws.workspace.composer.model_picker.p2.visible_keys, working);
        assert_eq!(ws.workspace.composer.available_models.len(), 1);
        assert_eq!(ws.workspace.composer.model_picker.available_slugs, ["gw-b"]);

        cx.set_global(Pcg(client));
        ws.workspace.composer.open_menu = ComposerMenu::Model;
        on_model_picker_open(ws, cx);
        assert!(handle_picker_action(
            ws,
            CA::Picker(PickerAction::ToggleModelVisibility {
                provider: "gw-b".into(),
                id: "shared".into(),
            }),
            cx,
        ));
        let expected = BTreeSet::from(["gw-a::".into(), "gw-b::".into()]);
        assert_eq!(ws.live.project_cache.picker.prefs.visible, Some(expected));
        let cat = cx.global::<Pcg>().0.model_catalog.clone();
        assert!(effective_visible_keys(&ws.live.project_cache.picker.prefs, &cat).is_empty());

        let mut persisted = SharedUiPrefs::new();
        ws.secondary.shared_prefs.apply_to_prefs(&mut persisted);
        assert_eq!(
            persisted
                .get("hermes.desktop.visible-models")
                .map(String::as_str),
            Some(r#"["gw-a::","gw-b::"]"#)
        );
    })
    .unwrap();
}

#[gpui::test]
fn k5_follow_default_is_origin_bound_and_drops_stale_generation(cx: &mut gpui::TestAppContext) {
    let (win, mut vcx) = open_window(cx);
    win.update(&mut vcx, |ws, _, cx| {
        let (tx, _rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        let mut a = Tab::new(10);
        a.chat.model = mdl("nous", "A");
        let mut b = Tab::new(20);
        b.chat.model = mdl("nous", "B");
        client.tabs = vec![a, b];
        client.selected = 0;
        cx.set_global(Pcg(client));
        ws.live.connection_generation = 1;

        // Open on A, queue FollowDefaultModel without immediate drain, switch to B, then sync.
        ws.workspace.composer.open_menu = ComposerMenu::Model;
        ws.workspace.composer.model_picker.p2.can_follow_default = true;
        on_model_picker_open(ws, cx);
        assert!(
            ws.workspace
                .composer
                .apply_action(CA::Picker(PickerAction::FollowDefaultModel))
        );
        cx.update_global::<Pcg, _>(|g, _| g.0.select(1));
        sync_picker_lifecycle(ws, cx);
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.selected, 1);
        assert_eq!(c.tabs[0].chat.model.model, "");
        assert_eq!(c.tabs[1].chat.model.model, "B");

        // Stale connection generation drops deferred FollowDefaultModel without clearing B.
        ws.workspace.composer.open_menu = ComposerMenu::Model;
        ws.workspace.composer.model_picker.p2.can_follow_default = true;
        on_model_picker_open(ws, cx);
        assert!(
            ws.workspace
                .composer
                .apply_action(CA::Picker(PickerAction::FollowDefaultModel))
        );
        ws.live.connection_generation = 2;
        sync_picker_lifecycle(ws, cx);
        assert_eq!(cx.global::<Pcg>().0.tabs[1].chat.model.model, "B");

        // Synchronous CA::Picker dispatch on current generation clears B immediately.
        ws.workspace.composer.open_menu = ComposerMenu::Model;
        ws.workspace.composer.model_picker.p2.can_follow_default = true;
        on_model_picker_open(ws, cx);
        ws.handle_composer_action(CA::Picker(PickerAction::FollowDefaultModel), cx);
        assert_eq!(cx.global::<Pcg>().0.tabs[1].chat.model.model, "");
    })
    .unwrap();
}

#[gpui::test]
fn k6_preset_restore_and_rollback_fenced_by_view_binding_and_rpc(cx: &mut gpui::TestAppContext) {
    let (win, mut vcx) = open_window(cx);
    win.update(&mut vcx, |ws, _, cx| {
        let (tx, mut rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        let mut a = Tab::new(1);
        a.binding = 7;
        a.chat.id = "sess-a".into();
        a.chat.model = mdl("nous", "original");
        let mut b = Tab::new(2);
        b.binding = 8;
        b.chat.id = "sess-b".into();
        b.chat.model = mdl("nous", "target");
        b.chat.info(&json!({"reasoning_effort": "low"}));
        client.tabs = vec![a, b];
        client.selected = 0;
        client.model_catalog = vec![prov("nous", "Nous", &["original", "target"])];
        seed_shared_prefs(
            ws,
            &[(
                "hermes.desktop.model-presets",
                r#"{"nous::target":{"effort":"high"}}"#,
            )],
        );
        ws.workspace.connection_id = "local".into();
        ws.workspace.composer.model_picker.slug_grouped = true;
        cx.set_global(Pcg(client));

        // Select target on A, then switch to B (already on target) before A's ACK.
        ws.workspace.composer.open_menu = ComposerMenu::Model;
        on_model_picker_open(ws, cx);
        ws.handle_composer_action(
            CA::SelectModelFrom {
                provider: "nous".into(),
                id: "target".into(),
            },
            cx,
        );
        let rpcs = drain_rpcs(&mut rx);
        let rpc_a = rpcs
            .iter()
            .find(|(_, m, p)| m == "session.mutate" && p["operation"] == "model")
            .map(|(id, _, _)| *id)
            .expect("model RPC on A");
        cx.update_global::<Pcg, _>(|g, _| g.0.select(1));
        sync_picker_lifecycle(ws, cx);
        assert_eq!(
            ws.live.project_cache.picker.pending_restore_presets.len(),
            1
        );
        assert!(
            drain_rpcs(&mut rx).is_empty(),
            "B must not consume A's restore"
        );

        // A's model ACK arrives -> preset restore targets A (sess-a), leaving B at low.
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: rpc_a,
                result: Ok(json!({"session_id": "sess-a", "provider": "nous", "model": "target"})),
            });
        });
        let _ = drain_rpcs(&mut rx); // capabilities refresh
        sync_picker_lifecycle(ws, cx);
        let restored: Vec<_> = drain_rpcs(&mut rx)
            .into_iter()
            .filter(|(_, m, p)| m == "session.mutate" && p["operation"] == "reasoning")
            .collect();
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].2["session_id"], "sess-a");
        assert_eq!(restored[0].2["payload"], json!({"effort": "high"}));
        let restore_rpc = restored[0].0;
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: restore_rpc,
                result: Ok(
                    json!({"session_id": "sess-a", "operation": "reasoning", "effort": "high"}),
                ),
            });
        });

        // Active preset edit on A to low; switch to B (with error) while A's RPC is pending.
        cx.update_global::<Pcg, _>(|g, _| g.0.select(0));
        sync_picker_lifecycle(ws, cx);
        ws.workspace.composer.open_menu = ComposerMenu::Model;
        on_model_picker_open(ws, cx);
        assert!(handle_picker_action(
            ws,
            CA::Picker(PickerAction::SetRowPreset {
                provider: "nous".into(),
                id: "target".into(),
                active: true,
                patch: RowPresetPatch {
                    effort: Some(Some("low".into())),
                    ..RowPresetPatch::default()
                },
            }),
            cx,
        ));
        let eff_rpc = drain_rpcs(&mut rx)
            .into_iter()
            .find(|(_, m, p)| m == "session.mutate" && p["operation"] == "reasoning")
            .map(|(id, _, _)| id)
            .expect("effort RPC on A");
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.select(1);
            g.0.tabs[1].error = "unrelated B error".into();
        });
        sync_picker_lifecycle(ws, cx);
        assert_eq!(
            ws.live.project_cache.picker.prefs.presets["nous::target"]
                .effort
                .as_deref(),
            Some("low"),
            "B's state and error must not roll back A's in-flight preset"
        );

        // Failing A's own RPC rolls back A's preset to high without touching B.
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: eff_rpc,
                result: Err("declined".into()),
            });
        });
        sync_picker_lifecycle(ws, cx);
        assert_eq!(
            ws.live.project_cache.picker.prefs.presets["nous::target"]
                .effort
                .as_deref(),
            Some("high")
        );
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.effort_options(&c.tabs[1]).map(|o| o.current), Some("low"));
    })
    .unwrap();
}

#[gpui::test]
fn k7_reauth_empty_models_and_reconnect_routes_to_providers_settings(
    cx: &mut gpui::TestAppContext,
) {
    let expected = "/settings?tab=providers&pview=accounts";
    assert_eq!(provider_reconnect_route("  "), expected);
    assert_eq!(provider_reconnect_route("custom:a/b"), expected);
    assert!(!provider_reconnect_route("codex").contains("provider="));

    let (win, mut vcx) = open_window(cx);
    win.update(&mut vcx, |ws, w, cx| {
        let (tx, mut rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        client.load_models();
        let models_rpc = drain_rpcs(&mut rx)
            .into_iter()
            .find(|(_, m, _)| m == "model.options")
            .map(|(id, _, _)| id)
            .expect("model.options RPC");
        client.event(Event::Result {
            id: models_rpc,
            result: Ok(json!({
                "providers": [{
                    "slug": "codex",
                    "name": "Codex",
                    "models": [],
                    "reauth_required": true,
                    "reauth_email": "ops@example.test"
                }]
            })),
        });
        project_models_and_effort(&client, &mut ws.live, &mut ws.workspace);
        assert_eq!(
            ws.workspace
                .composer
                .model_picker
                .p2
                .expired_providers
                .len(),
            1
        );
        assert_eq!(
            ws.workspace.composer.model_picker.p2.expired_providers[0].slug,
            "codex"
        );
        assert!(ws.workspace.composer.available_models.is_empty());

        cx.set_global(Pcg(client));
        let toasts_before = ws.shell.toasts.len();
        ws.workspace.composer.open_menu = ComposerMenu::Model;
        assert!(handle_picker_action_in(
            ws,
            CA::Picker(PickerAction::ReconnectProvider("codex".into())),
            Some(w),
            cx,
        ));
        assert_eq!(ws.shell.active_nav, NavDestination::Settings);
        assert!(!ws.shell.show_tab_bar);
        assert_eq!(
            ws.secondary.status(cx).route.as_deref(),
            Some("/settings?tab=providers&pview=accounts")
        );
        assert_eq!(ws.shell.toasts.len(), toasts_before);

        // Windowless dispatch also updates nav immediately and opens route on flush.
        ws.shell.select_nav(NavDestination::Chats);
        ws.workspace.composer.open_menu = ComposerMenu::Model;
        assert!(handle_picker_action(
            ws,
            CA::Picker(PickerAction::ReconnectProvider("nous".into())),
            cx,
        ));
        assert_eq!(ws.shell.active_nav, NavDestination::Settings);
    })
    .unwrap();
    vcx.run_until_parked();
    win.read_with(&vcx, |ws, cx| {
        assert_eq!(
            ws.secondary.status(cx).route.as_deref(),
            Some("/settings?tab=providers&pview=accounts")
        );
    })
    .unwrap();
}

#[gpui::test]
fn k8_custom_model_and_recent_held_until_model_rpc_accepted(cx: &mut gpui::TestAppContext) {
    let (win, mut vcx) = open_window(cx);
    win.update(&mut vcx, |ws, _, cx| {
        let (tx, mut rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        client.tabs[0].binding = 3;
        client.tabs[0].chat.id = "sess-1".into();
        client.tabs[0].chat.model = mdl("nous", "h4");
        client.model_catalog = vec![prov("nous", "Nous", &["h4"])];
        seed_shared_prefs(
            ws,
            &[("hermes.desktop.visible-models", r#"["nous::","other::m"]"#)],
        );
        ws.workspace.composer.model_picker.slug_grouped = true;
        cx.set_global(Pcg(client));

        let submit_and_pick = |ws: &mut Ws, id: &str, cx: &mut gpui::Context<Ws>| {
            ws.workspace.composer.open_menu = ComposerMenu::Model;
            assert!(handle_picker_action(
                ws,
                CA::Picker(PickerAction::SubmitCustomModel {
                    provider: "nous".into(),
                    id: id.into(),
                }),
                cx,
            ));
            ws.handle_composer_action(
                CA::SelectModelFrom {
                    provider: "nous".into(),
                    id: id.into(),
                },
                cx,
            );
        };

        // 1. Rejected RPC discards custom save and leaves recents/visible untouched.
        submit_and_pick(ws, "nous/bad", cx);
        assert!(ws.live.project_cache.picker.prefs.custom_models.is_empty());
        assert!(ws.live.project_cache.picker.prefs.recent_models.is_empty());
        let rpc1 = drain_rpcs(&mut rx).pop().expect("rpc1").0;
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: rpc1,
                result: Err("unknown model".into()),
            });
            g.0.record_model_pick_outcome(rpc1, 3, &mdl("nous", "nous/bad"), false);
        });
        sync_picker_lifecycle(ws, cx);
        assert!(ws.live.project_cache.picker.prefs.custom_models.is_empty());
        assert!(ws.live.project_cache.picker.prefs.recent_models.is_empty());
        assert!(
            ws.workspace
                .composer
                .model_picker
                .p2
                .custom_models
                .is_empty()
        );
        assert_eq!(
            ws.live.project_cache.picker.prefs.visible,
            Some(BTreeSet::from(["nous::".into(), "other::m".into()]))
        );

        // 2. Unconfirmed confirmation_required also discards.
        cx.update_global::<Pcg, _>(|g, _| g.0.tabs[0].error.clear());
        submit_and_pick(ws, "nous/guarded", cx);
        let rpc2 = drain_rpcs(&mut rx).pop().expect("rpc2").0;
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: rpc2,
                result: Ok(json!({
                    "session_id": "sess-1",
                    "status": "confirmation_required",
                    "confirm": "tok-1",
                    "confirm_message": "costly"
                })),
            });
        });
        sync_picker_lifecycle(ws, cx);
        assert!(ws.live.project_cache.picker.prefs.custom_models.is_empty());
        assert!(ws.live.project_cache.picker.prefs.recent_models.is_empty());

        // 3. Accepted RPC commits custom model, updates visibility sentinel, and writes recent.
        cx.update_global::<Pcg, _>(|g, _| g.0.tabs[0].clear_confirmation());
        submit_and_pick(ws, "nous/good", cx);
        let rpc3 = drain_rpcs(&mut rx).pop().expect("rpc3").0;
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: rpc3,
                result: Ok(json!({
                    "session_id": "sess-1",
                    "provider": "nous",
                    "model": "nous/good"
                })),
            });
            g.0.record_model_pick_outcome(rpc3, 3, &mdl("nous", "nous/good"), true);
        });
        sync_picker_lifecycle(ws, cx);
        assert!(
            ws.live
                .project_cache
                .picker
                .prefs
                .custom_models
                .iter()
                .any(|c| c.provider == "nous" && c.model == "nous/good")
        );
        assert_eq!(
            ws.live
                .project_cache
                .picker
                .prefs
                .recent_models
                .first()
                .map(|r| r.key.as_str()),
            Some("nous::nous/good")
        );
        assert_eq!(
            ws.live.project_cache.picker.prefs.visible,
            Some(BTreeSet::from([
                "nous::nous/good".into(),
                "other::m".into()
            ]))
        );
    })
    .unwrap();
}

#[gpui::test]
fn k10_fast_variant_daybreak_and_inactive_context_route_to_real_handlers(
    cx: &mut gpui::TestAppContext,
) {
    let (win, mut vcx) = open_window(cx);
    win.update(&mut vcx, |ws, _, cx| {
        let (tx, mut rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        client.tabs[0].binding = 5;
        client.tabs[0].chat.id = "sess-k10".into();
        client.tabs[0].chat.model = mdl("nous", "m");
        client.load_models();
        let mid = drain_rpcs(&mut rx).pop().expect("models rpc").0;
        client.event(Event::Result {
            id: mid,
            result: Ok(json!({
                "providers": [{
                    "slug": "nous",
                    "name": "Nous",
                    "models": ["m", "m-fast", "m-900k", "other", "other-900k"],
                    "capabilities": {
                        "m": {"reasoning": true, "fast": false, "daybreak": true},
                        "other": {"reasoning": true, "fast": false, "daybreak": true}
                    }
                }]
            })),
        });
        project_models_and_effort(&client, &mut ws.live, &mut ws.workspace);
        cx.set_global(Pcg(client));
        ws.workspace.composer.open_menu = ComposerMenu::Model;
        on_model_picker_open(ws, cx);

        // Active fast_variant (no fast param) selects m-fast without config.set fast.
        assert!(handle_picker_action(
            ws,
            CA::Picker(PickerAction::SetRowPreset {
                provider: "nous".into(),
                id: "m".into(),
                active: true,
                patch: RowPresetPatch {
                    service_tier: Some(Some("priority".into())),
                    fast_variant: Some(true),
                    ..RowPresetPatch::default()
                },
            }),
            cx,
        ));
        let rpcs = drain_rpcs(&mut rx);
        assert!(rpcs.iter().all(|(_, m, _)| m != "config.set"));
        assert!(rpcs.iter().any(|(_, m, p)| {
            m == "session.mutate"
                && p["operation"] == "model"
                && p["payload"] == json!({"provider": "nous", "model": "m-fast"})
        }));

        // Active fast_variant false selects base m without config.set fast.
        assert!(handle_picker_action(
            ws,
            CA::Picker(PickerAction::SetRowPreset {
                provider: "nous".into(),
                id: "m".into(),
                active: true,
                patch: RowPresetPatch {
                    service_tier: Some(Some("normal".into())),
                    fast_variant: Some(false),
                    ..RowPresetPatch::default()
                },
            }),
            cx,
        ));
        let rpcs = drain_rpcs(&mut rx);
        assert!(rpcs.iter().all(|(_, m, _)| m != "config.set"));
        assert!(rpcs.iter().any(|(_, m, p)| {
            m == "session.mutate"
                && p["operation"] == "model"
                && p["payload"] == json!({"provider": "nous", "model": "m"})
        }));

        // Inactive daybreak routes to profile-level config.set daybreak.
        assert!(handle_picker_action(
            ws,
            CA::Picker(PickerAction::SetRowPreset {
                provider: "nous".into(),
                id: "other".into(),
                active: false,
                patch: RowPresetPatch {
                    daybreak: Some(true),
                    ..RowPresetPatch::default()
                },
            }),
            cx,
        ));
        let rpcs = drain_rpcs(&mut rx);
        assert!(cx.global::<Pcg>().0.daybreak);
        assert!(rpcs.iter().any(|(_, m, p)| {
            m == "config.set"
                && *p == json!({"key": "daybreak", "profile": "default", "value": true})
        }));

        // Inactive extended_context selects the matching -900k sibling model.
        assert!(handle_picker_action(
            ws,
            CA::Picker(PickerAction::SetRowPreset {
                provider: "nous".into(),
                id: "other".into(),
                active: false,
                patch: RowPresetPatch {
                    extended_context: Some(true),
                    ..RowPresetPatch::default()
                },
            }),
            cx,
        ));
        let rpcs = drain_rpcs(&mut rx);
        assert!(rpcs.iter().any(|(_, m, p)| {
            m == "session.mutate"
                && p["operation"] == "model"
                && p["payload"] == json!({"provider": "nous", "model": "other-900k"})
        }));
    })
    .unwrap();
}
