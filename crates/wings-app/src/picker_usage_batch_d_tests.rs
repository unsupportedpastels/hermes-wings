//! Regression tests for model-picker speed outcome, dimension-scoped rollback,
//! route handling, pending custom visibility isolation, restore order, and
//! open-draft projection.

use std::collections::BTreeSet;

use gpui::{BorrowAppContext, VisualTestContext};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_composer::model::{
    ComposerAction as CA, ComposerMenu, EffortLevel, EffortOption, PickerAction, RowPresetPatch,
};
use wings_protocol::api::{Command, Event};
use wings_protocol::core::{CatalogProvider, Client, Model, ModelCaps, Phase};

use super::{
    PickerPrefs, effective_visible_keys, handle_picker_action, on_model_picker_open,
    project_models_catalog, provider_reconnect_route, sync_picker_lifecycle, working_visible_keys,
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

fn find_rpc(rx: &mut UnboundedReceiver<Command>, method: &str, op_or_key: &str) -> u64 {
    let Some(id) = drain_rpcs(rx).into_iter().find_map(|(id, m, p)| {
        let hit = m == method
            && (p.get("operation").and_then(Value::as_str) == Some(op_or_key)
                || p.get("key").and_then(Value::as_str) == Some(op_or_key));
        hit.then_some(id)
    }) else {
        panic!("missing RPC {method} ({op_or_key})");
    };
    id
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

fn seed_prefs(ws: &mut Ws, entries: &[(&str, &str)]) {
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
fn k6_rejected_speed_change_rolls_back_and_accepted_confirms(cx: &mut gpui::TestAppContext) {
    let (win, mut vcx) = open_window(cx);
    win.update(&mut vcx, |ws, _, cx| {
        let (tx, mut rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        client.tabs[0].binding = 7;
        client.tabs[0].chat.id = "sess-speed".into();
        client.tabs[0].chat.model = mdl("nous", "pf");
        client.tabs[0]
            .chat
            .info(&json!({"fast_mode": false, "service_tier": "normal"}));
        let mut p = prov("nous", "Nous", &["pf"]);
        p.capabilities.insert(
            "pf".into(),
            ModelCaps {
                fast: true,
                reasoning: true,
                ..ModelCaps::default()
            },
        );
        client.model_catalog = vec![p];
        ws.workspace.connection_id = "local".into();
        ws.workspace.composer.model_picker.slug_grouped = true;
        cx.set_global(Pcg(client));
        ws.workspace.composer.open_menu = ComposerMenu::Model;
        on_model_picker_open(ws, cx);

        let set_tier = |ws: &mut Ws, tier: &str, cx: &mut gpui::Context<Ws>| {
            assert!(handle_picker_action(
                ws,
                CA::Picker(PickerAction::SetRowPreset {
                    provider: "nous".into(),
                    id: "pf".into(),
                    active: true,
                    patch: RowPresetPatch {
                        service_tier: Some(Some(tier.into())),
                        ..RowPresetPatch::default()
                    },
                }),
                cx,
            ));
        };

        // 1. Explicit rejection rolls back both saved preset and live tier.
        set_tier(ws, "priority", cx);
        let r1 = find_rpc(&mut rx, "config.set", "fast");
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: r1,
                result: Err("unsupported".into()),
            });
            g.0.record_option_write_outcome(r1, false);
        });
        sync_picker_lifecycle(ws, cx);
        assert_eq!(
            ws.live.project_cache.picker.prefs.presets.get("nous::pf"),
            None
        );
        let c = &cx.global::<Pcg>().0;
        assert_ne!(c.model_toggles(&c.tabs[0]).fast, Some(true));

        // 2. Disappearance without explicit outcome fails closed (rolls back, never confirms).
        set_tier(ws, "priority", cx);
        let r2 = find_rpc(&mut rx, "config.set", "fast");
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: r2,
                result: Err("dropped".into()),
            });
        });
        sync_picker_lifecycle(ws, cx);
        assert_eq!(
            ws.live.project_cache.picker.prefs.presets.get("nous::pf"),
            None
        );
        let c = &cx.global::<Pcg>().0;
        assert_ne!(c.model_toggles(&c.tabs[0]).fast, Some(true));

        // 3. Explicit acceptance confirms even if an unrelated tab error exists.
        set_tier(ws, "priority", cx);
        let r3 = find_rpc(&mut rx, "config.set", "fast");
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.tabs[0].error = "unrelated error".into();
            g.0.event(Event::Result {
                id: r3,
                result: Ok(json!({"key": "fast", "value": "fast"})),
            });
            g.0.record_option_write_outcome(r3, true);
        });
        sync_picker_lifecycle(ws, cx);
        assert_eq!(
            ws.live.project_cache.picker.prefs.presets["nous::pf"]
                .service_tier
                .as_deref(),
            Some("priority")
        );
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.model_toggles(&c.tabs[0]).fast, Some(true));
    })
    .unwrap();
}

#[gpui::test]
fn k6_rejected_effort_reverts_only_effort_when_speed_also_changed(cx: &mut gpui::TestAppContext) {
    let (win, mut vcx) = open_window(cx);
    win.update(&mut vcx, |ws, _, cx| {
        let (tx, mut rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        client.tabs[0].binding = 7;
        client.tabs[0].chat.id = "sess-dim".into();
        client.tabs[0].chat.model = mdl("nous", "pf");
        let mut p = prov("nous", "Nous", &["pf"]);
        p.capabilities.insert(
            "pf".into(),
            ModelCaps {
                fast: true,
                reasoning: true,
                ..ModelCaps::default()
            },
        );
        client.model_catalog = vec![p];
        ws.workspace.connection_id = "local".into();
        ws.workspace.composer.model_picker.slug_grouped = true;
        cx.set_global(Pcg(client));
        ws.workspace.composer.open_menu = ComposerMenu::Model;
        on_model_picker_open(ws, cx);

        assert!(handle_picker_action(
            ws,
            CA::Picker(PickerAction::SetRowPreset {
                provider: "nous".into(),
                id: "pf".into(),
                active: true,
                patch: RowPresetPatch {
                    effort: Some(Some("high".into())),
                    ..RowPresetPatch::default()
                },
            }),
            cx,
        ));
        let eff_rpc = find_rpc(&mut rx, "session.mutate", "reasoning");

        assert!(handle_picker_action(
            ws,
            CA::Picker(PickerAction::SetRowPreset {
                provider: "nous".into(),
                id: "pf".into(),
                active: true,
                patch: RowPresetPatch {
                    service_tier: Some(Some("priority".into())),
                    ..RowPresetPatch::default()
                },
            }),
            cx,
        ));
        let tier_rpc = find_rpc(&mut rx, "config.set", "fast");

        // Reject effort while speed RPC is still in flight.
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: eff_rpc,
                result: Err("declined".into()),
            });
        });
        sync_picker_lifecycle(ws, cx);
        let saved = &ws.live.project_cache.picker.prefs.presets["nous::pf"];
        assert_eq!(saved.effort, None);
        assert_eq!(saved.service_tier.as_deref(), Some("priority"));

        // Confirm speed RPC afterwards: stays intact despite effort's tab.error.
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: tier_rpc,
                result: Ok(json!({"key": "fast", "value": "fast"})),
            });
            g.0.record_option_write_outcome(tier_rpc, true);
        });
        sync_picker_lifecycle(ws, cx);
        let saved = &ws.live.project_cache.picker.prefs.presets["nous::pf"];
        assert_eq!(saved.effort, None);
        assert_eq!(saved.service_tier.as_deref(), Some("priority"));
        assert!(
            ws.live
                .project_cache
                .picker
                .pending_active_presets
                .is_empty()
        );

        // Superseding the same dimension (effort) blocks the older failure from overwriting.
        cx.update_global::<Pcg, _>(|g, _| g.0.tabs[0].error.clear());
        assert!(handle_picker_action(
            ws,
            CA::Picker(PickerAction::SetRowPreset {
                provider: "nous".into(),
                id: "pf".into(),
                active: true,
                patch: RowPresetPatch {
                    effort: Some(Some("high".into())),
                    ..RowPresetPatch::default()
                },
            }),
            cx,
        ));
        let old_eff = find_rpc(&mut rx, "session.mutate", "reasoning");
        assert!(handle_picker_action(
            ws,
            CA::Picker(PickerAction::SetRowPreset {
                provider: "nous".into(),
                id: "pf".into(),
                active: false,
                patch: RowPresetPatch {
                    effort: Some(Some("low".into())),
                    ..RowPresetPatch::default()
                },
            }),
            cx,
        ));
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: old_eff,
                result: Err("stale".into()),
            });
        });
        sync_picker_lifecycle(ws, cx);
        assert_eq!(
            ws.live.project_cache.picker.prefs.presets["nous::pf"]
                .effort
                .as_deref(),
            Some("low")
        );
    })
    .unwrap();
}

#[test]
fn k7_reconnect_route_targets_accounts_view_without_unread_provider_param() {
    for slug in ["", "   ", "codex", "nous", "custom:a/b"] {
        let route = provider_reconnect_route(slug);
        assert_eq!(route, "/settings?tab=providers&pview=accounts");
        assert!(!route.contains("provider="));
    }
}

#[gpui::test]
fn k8_pending_custom_visibility_never_leaks_into_concurrent_edit(cx: &mut gpui::TestAppContext) {
    let (win, mut vcx) = open_window(cx);
    win.update(&mut vcx, |ws, _, cx| {
        let (tx, mut rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        client.tabs[0].binding = 4;
        client.tabs[0].chat.id = "sess-k8".into();
        client.tabs[0].chat.model = mdl("gw-b", "shared");
        client.model_catalog = vec![
            prov("gw-a", "Gateway", &["shared"]),
            prov("gw-b", "Gateway", &["shared"]),
        ];
        seed_prefs(
            ws,
            &[(
                "hermes.desktop.visible-models",
                r#"["GW-A::","gw-b::shared"]"#,
            )],
        );
        project_models_catalog(
            &client,
            &mdl("gw-b", "shared"),
            &mut ws.live,
            &mut ws.workspace,
            0,
        );
        assert_eq!(
            working_visible_keys(&ws.live.project_cache.picker.prefs, &client.model_catalog),
            BTreeSet::from(["gw-a::".into(), "gw-b::shared".into()])
        );
        ws.workspace.composer.model_picker.slug_grouped = true;
        cx.set_global(Pcg(client));
        ws.workspace.composer.open_menu = ComposerMenu::Model;
        on_model_picker_open(ws, cx);

        // Submit & pick custom gw-a::shared (stays pending RPC).
        assert!(handle_picker_action(
            ws,
            CA::Picker(PickerAction::SubmitCustomModel {
                provider: "gw-a".into(),
                id: "shared".into(),
            }),
            cx,
        ));
        assert_eq!(
            ws.workspace.composer.model_picker.p2.visible_keys,
            BTreeSet::from(["gw-a::".into(), "gw-b::shared".into()])
        );
        ws.handle_composer_action(
            CA::SelectModelFrom {
                provider: "gw-a".into(),
                id: "shared".into(),
            },
            cx,
        );
        let rpc_a = find_rpc(&mut rx, "session.mutate", "model");

        // While gw-a pick is pending, hide gw-b's last row.
        assert!(handle_picker_action(
            ws,
            CA::Picker(PickerAction::ToggleModelVisibility {
                provider: "gw-b".into(),
                id: "shared".into(),
            }),
            cx,
        ));
        let mut persisted = SharedUiPrefs::new();
        ws.secondary.shared_prefs.apply_to_prefs(&mut persisted);
        assert_eq!(
            persisted
                .get("hermes.desktop.visible-models")
                .map(String::as_str),
            Some(r#"["gw-a::","gw-b::"]"#)
        );

        // Reject gw-a pick -> custom list stays empty and gw-a stays hidden.
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: rpc_a,
                result: Err("rejected".into()),
            });
            g.0.record_model_pick_outcome(rpc_a, 4, &mdl("gw-a", "shared"), false);
        });
        sync_picker_lifecycle(ws, cx);
        let cat = cx.global::<Pcg>().0.model_catalog.clone();
        assert!(ws.live.project_cache.picker.prefs.custom_models.is_empty());
        assert!(effective_visible_keys(&ws.live.project_cache.picker.prefs, &cat).is_empty());

        // Same-batch un-drained SubmitCustomModel + ToggleModelVisibility also strips gw-a::shared.
        seed_prefs(
            ws,
            &[(
                "hermes.desktop.visible-models",
                r#"["GW-A::","gw-b::shared"]"#,
            )],
        );
        ws.workspace.composer.model_picker.p2.visible_keys =
            working_visible_keys(&ws.live.project_cache.picker.prefs, &cat);
        assert!(
            ws.workspace
                .composer
                .apply_action(CA::Picker(PickerAction::SubmitCustomModel {
                    provider: "gw-a".into(),
                    id: "shared".into(),
                }))
        );
        assert!(ws.workspace.composer.apply_action(CA::Picker(
            PickerAction::ToggleModelVisibility {
                provider: "gw-b".into(),
                id: "shared".into(),
            }
        )));
        sync_picker_lifecycle(ws, cx);
        assert_eq!(
            ws.live.project_cache.picker.prefs.visible,
            Some(BTreeSet::from(["gw-a::".into(), "gw-b::".into()]))
        );

        // Accepting gw-a after hiding gw-b commits gw-a::shared while keeping gw-b:: hidden.
        cx.update_global::<Pcg, _>(|g, _| g.0.tabs[0].error.clear());
        ws.live.project_cache.picker.staged_custom_saves.clear();
        assert!(handle_picker_action(
            ws,
            CA::Picker(PickerAction::SubmitCustomModel {
                provider: "gw-a".into(),
                id: "shared".into(),
            }),
            cx,
        ));
        ws.handle_composer_action(
            CA::SelectModelFrom {
                provider: "gw-a".into(),
                id: "shared".into(),
            },
            cx,
        );
        let rpc_ok = find_rpc(&mut rx, "session.mutate", "model");
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: rpc_ok,
                result: Ok(json!({"session_id": "sess-k8", "provider": "gw-a", "model": "shared"})),
            });
            g.0.record_model_pick_outcome(rpc_ok, 4, &mdl("gw-a", "shared"), true);
        });
        sync_picker_lifecycle(ws, cx);
        assert_eq!(
            ws.live.project_cache.picker.prefs.visible,
            Some(BTreeSet::from(["gw-a::shared".into(), "gw-b::".into()]))
        );
    })
    .unwrap();
}

#[gpui::test]
fn k10_draft_fast_sibling_restore_preserves_effort_and_projects_open_toggle(
    cx: &mut gpui::TestAppContext,
) {
    let (win, mut vcx) = open_window(cx);
    win.update(&mut vcx, |ws, _, cx| {
        let (tx, mut rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        client.tabs[0].binding = 7;
        client.tabs[0].chat.id.clear(); // unsaved draft
        client.tabs[0].chat.model = mdl("nous", "other");
        client.load_models();
        let Some(mid) = drain_rpcs(&mut rx).into_iter().next().map(|(id, _, _)| id) else {
            panic!("expected model.options RPC");
        };
        client.event(Event::Result {
            id: mid,
            result: Ok(json!({
                "providers": [{
                    "slug": "nous",
                    "name": "Nous",
                    "models": ["other", "m", "m-fast"],
                    "capabilities": {
                        "other": {"reasoning": true, "fast": false},
                        "m": {"reasoning": true, "fast": false},
                        "m-fast": {"reasoning": true, "fast": false}
                    }
                }]
            })),
        });
        seed_prefs(
            ws,
            &[(
                "hermes.desktop.model-presets",
                r#"{"nous::m":{"effort":"high","serviceTier":"priority"}}"#,
            )],
        );
        project_models_and_effort(&client, &mut ws.live, &mut ws.workspace);
        ws.workspace.composer.model_picker.slug_grouped = true;
        cx.set_global(Pcg(client));

        // 1. Selecting inactive family `m` restores `m-fast` FIRST, then preserves `high` effort.
        ws.workspace.composer.open_menu = ComposerMenu::Model;
        on_model_picker_open(ws, cx);
        ws.handle_composer_action(
            CA::SelectModelFrom {
                provider: "nous".into(),
                id: "m".into(),
            },
            cx,
        );
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.tabs[0].chat.model.model, "m-fast");
        assert_eq!(
            c.effort_options(&c.tabs[0]).map(|o| o.current),
            Some("high")
        );

        // 2. Open draft picker: toggle Fast OFF -> immediately projects `m` keeping menu open.
        ws.workspace.composer.open_menu = ComposerMenu::Model;
        ws.workspace.composer.model_picker.p2.open_submenu_key = Some("nous::m".into());
        on_model_picker_open(ws, cx);
        assert_eq!(ws.workspace.composer.model_id, "m-fast");
        assert!(
            ws.workspace
                .composer
                .options
                .contains(&EffortOption::Fast(true))
        );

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
        assert_eq!(ws.workspace.composer.open_menu, ComposerMenu::Model);
        assert_eq!(
            ws.workspace
                .composer
                .model_picker
                .p2
                .open_submenu_key
                .as_deref(),
            Some("nous::m")
        );
        assert_eq!(ws.workspace.composer.model_id, "m");
        assert!(
            ws.workspace
                .composer
                .options
                .contains(&EffortOption::Fast(false))
        );
        assert_eq!(cx.global::<Pcg>().0.tabs[0].chat.model.model, "m");

        // 3. Toggle Fast ON again while menu stays open -> projects `m-fast` immediately.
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
        assert_eq!(ws.workspace.composer.open_menu, ComposerMenu::Model);
        assert_eq!(ws.workspace.composer.model_id, "m-fast");
        assert!(
            ws.workspace
                .composer
                .options
                .contains(&EffortOption::Fast(true))
        );

        // 4. Draft effort mutation also projects immediately while menu stays open.
        assert!(handle_picker_action(
            ws,
            CA::Picker(PickerAction::SetRowPreset {
                provider: "nous".into(),
                id: "m".into(),
                active: true,
                patch: RowPresetPatch {
                    effort: Some(Some("low".into())),
                    ..RowPresetPatch::default()
                },
            }),
            cx,
        ));
        assert_eq!(ws.workspace.composer.open_menu, ComposerMenu::Model);
        assert_eq!(
            ws.workspace.composer.selected_effort,
            Some(EffortLevel::Low)
        );
        assert!(drain_rpcs(&mut rx).is_empty());

        // 5. Param-fast draft restore keeps base model and preserves saved effort.
        seed_prefs(
            ws,
            &[(
                "hermes.desktop.model-presets",
                r#"{"nous::other":{"effort":"high","serviceTier":"priority"}}"#,
            )],
        );
        cx.update_global::<Pcg, _>(|g, _| {
            if let Some(caps) = g.0.model_catalog[0].capabilities.get_mut("other") {
                caps.fast = true;
            }
        });
        ws.live.project_cache.invalidate_models();
        ws.workspace.composer.model_picker.p2.row_caps.clear();
        ws.workspace.composer.open_menu = ComposerMenu::Model;
        on_model_picker_open(ws, cx);
        ws.handle_composer_action(
            CA::SelectModelFrom {
                provider: "nous".into(),
                id: "other".into(),
            },
            cx,
        );
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.tabs[0].chat.model.model, "other");
        assert_eq!(
            c.effort_options(&c.tabs[0]).map(|o| o.current),
            Some("high")
        );
        assert_eq!(c.model_toggles(&c.tabs[0]).fast, Some(true));
    })
    .unwrap();
}

#[gpui::test]
fn nonowner_window_does_not_consume_owners_accepted_speed_outcome(cx: &mut gpui::TestAppContext) {
    for owner_first in [true, false] {
        let (owner, mut owner_vcx) = open_window(cx);
        let opts = RuntimeOptions::default();
        let other = cx.add_window(|_, cx| {
            Ws::from_loaded(LoadedWorkspace::empty(None), CM::Connected, opts, cx)
        });
        let rpc_id = owner
            .update(&mut owner_vcx, |ws, _, cx| {
                let (tx, mut rx) = unbounded_channel();
                let mut client = Client::new(tx);
                client.phase = Phase::Online;
                client.tabs[0].view_id = 10;
                client.tabs[0].binding = 7;
                client.tabs[0].chat.id = "sess-speed-mw".into();
                client.tabs[0].chat.model = mdl("nous", "pf");
                client.tabs[0]
                    .chat
                    .info(&json!({"fast_mode": false, "service_tier": "normal"}));
                let mut p = prov("nous", "Nous", &["pf"]);
                p.capabilities.insert(
                    "pf".into(),
                    ModelCaps {
                        fast: true,
                        reasoning: true,
                        ..ModelCaps::default()
                    },
                );
                client.model_catalog = vec![p];
                ws.workspace.connection_id = "local".into();
                ws.workspace.composer.model_picker.slug_grouped = true;
                cx.set_global(Pcg(client));
                ws.workspace.composer.open_menu = ComposerMenu::Model;
                on_model_picker_open(ws, cx);
                assert!(handle_picker_action(
                    ws,
                    CA::Picker(PickerAction::SetRowPreset {
                        provider: "nous".into(),
                        id: "pf".into(),
                        active: true,
                        patch: RowPresetPatch {
                            service_tier: Some(Some("priority".into())),
                            ..RowPresetPatch::default()
                        },
                    }),
                    cx,
                ));
                let id = find_rpc(&mut rx, "config.set", "fast");
                cx.update_global::<Pcg, _>(|g, _| {
                    g.0.event(Event::Result {
                        id,
                        result: Ok(json!({"key": "fast", "value": "fast"})),
                    });
                });
                id
            })
            .unwrap();
        assert!(rpc_id > 0);
        if owner_first {
            owner
                .update(&mut owner_vcx, |ws, _, cx| sync_picker_lifecycle(ws, cx))
                .unwrap();
            other
                .update(cx, |ws, _, cx| sync_picker_lifecycle(ws, cx))
                .unwrap();
        } else {
            other
                .update(cx, |ws, _, cx| sync_picker_lifecycle(ws, cx))
                .unwrap();
            owner
                .update(&mut owner_vcx, |ws, _, cx| sync_picker_lifecycle(ws, cx))
                .unwrap();
        }
        owner
            .read_with(&owner_vcx, |ws, cx| {
                assert_eq!(
                    ws.live.project_cache.picker.prefs.presets["nous::pf"]
                        .service_tier
                        .as_deref(),
                    Some("priority"),
                    "owner_first={owner_first}"
                );
                let c = &cx.global::<Pcg>().0;
                assert_eq!(c.model_toggles(&c.tabs[0]).fast, Some(true));
            })
            .unwrap();
    }
}

#[path = "toolmodel_p08_tests.rs"]
mod toolmodel_p08_tests;

#[path = "toolmodel_p09_tests.rs"]
mod toolmodel_p09_tests;
