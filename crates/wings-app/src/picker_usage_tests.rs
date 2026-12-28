//! Deterministic unit tests for Phase 1 model picker projection, density,
//! provider usage heading chips, cache invalidation, and status-bar plan-chip gating.

use std::collections::BTreeSet;

use tokio::sync::mpsc::unbounded_channel;
use wings_composer::model::model_picker_usage::compute_provider_usage_chip;
use wings_composer::model::{ModelPickerDensity, UsageChipTone};
use wings_protocol::core::picker_usage::{
    LastKnownReason, PoolAccountState, ProviderUsage, ProviderUsageAccount, ProviderUsageLastKnown,
    ProviderUsageShare, UsageDisplayMode,
};
use wings_protocol::core::{CatalogProvider, Client, ProviderUsageWindow};
use wings_shell::model::StatusBarModel;
use wings_shell::status_bar::{
    PlanUsageMeta, PlanUsageTone, plan_usage_fg, plan_usage_tone, plan_usage_tooltip,
    status_bar_menu_items,
};
use wings_ui::Theme;

use super::{PickerPrefs, collapse_model_families, effective_visible_keys, project_models_catalog};
use crate::fixture_loader::LoadedWorkspace;
use crate::live_client::LiveState;
use crate::live_project_rows::project_models_and_effort;
use crate::prefs::SharedUiPrefs;
use crate::upstream::GatewayPortalUpstream;

const NOW_MS: u64 = 1_797_868_800_000; // 2026-12-21T16:00:00Z
const IN_2H: &str = "2026-12-21T18:00:00Z";
const PAST_1H: &str = "2026-12-21T15:00:00Z";
const PAST_10M: &str = "2026-12-21T15:50:00Z";

fn provider(slug: &str, name: &str, models: &[&str]) -> CatalogProvider {
    CatalogProvider {
        slug: slug.into(),
        name: name.into(),
        models: models.iter().map(|s| (*s).into()).collect(),
        ..CatalogProvider::default()
    }
}

fn seed() -> (Client, LiveState, LoadedWorkspace) {
    crate::install_test_guards();
    let http = GatewayPortalUpstream::offline().shared_client();
    (
        Client::new(unbounded_channel().0),
        LiveState::new(http),
        LoadedWorkspace::empty(None),
    )
}

#[path = "picker_usage_options_tests.rs"]
mod options;

#[test]
fn collapse_families_and_moa_bypass() {
    let fams = collapse_model_families(
        "openai-codex",
        &[
            "gpt-6-sol".into(),
            "gpt-6-sol-fast".into(),
            "gpt-6-sol-900k".into(),
            "gpt-6-sol-20261213".into(),
            "orphan-fast".into(),
            "orphan-900k".into(),
        ],
    );
    assert_eq!(fams.len(), 3);
    assert_eq!(fams[0].id, "gpt-6-sol");
    assert_eq!(fams[0].fast_id.as_deref(), Some("gpt-6-sol-fast"));
    assert_eq!(fams[0].context_id.as_deref(), Some("gpt-6-sol-900k"));
    assert_eq!(fams[1].id, "orphan-fast");
    assert_eq!(fams[2].id, "orphan-900k");

    let moa = collapse_model_families("moa", &["review".into(), "review-20261213".into()]);
    assert_eq!(moa.len(), 2);
}

#[test]
fn visibility_known_sentinel_and_900k_folding() {
    let cat = vec![
        provider(
            "codex",
            "Codex",
            &["gpt-6", "gpt-6-900k", "gpt-6-new", "gpt-5"],
        ),
        provider("hidden", "Hidden", &["h1", "h2"]),
        provider("fresh", "Fresh", &["f1"]),
    ];
    let prefs = PickerPrefs {
        visible: Some(BTreeSet::from([
            "codex::gpt-6-900k".into(),
            "hidden::".into(),
        ])),
        known: Some(BTreeSet::from([
            "codex::gpt-6".into(),
            "codex::gpt-5".into(),
        ])),
        ..PickerPrefs::default()
    };
    let vis = effective_visible_keys(&prefs, &cat);
    assert!(vis.contains("codex::gpt-6"), "900k folds into base");
    assert!(
        vis.contains("codex::gpt-6-new"),
        "unknown new model admitted"
    );
    assert!(
        !vis.contains("codex::gpt-5"),
        "known hidden model stays hidden"
    );
    assert!(!vis.contains("hidden::h1"), "sentinel hides provider");
    assert!(
        vis.contains("fresh::f1"),
        "unmentioned provider gets defaults"
    );
    assert!(vis.iter().all(|k| !k.ends_with("::")));
}

#[test]
fn projection_orders_nous_first_applies_prefs_density_and_invalidates_on_usage() {
    let (mut c, mut l, mut ws) = seed();
    let mut shared = SharedUiPrefs::new();
    shared.insert(
        "hermes.desktop.visible-models".into(),
        r#"["gw-a::shared","gw-b::shared","nous::hermes-4"]"#.into(),
    );
    shared.insert(
        "hermes.desktop.favorite-models".into(),
        r#"["gw-b::shared","gw-a::shared"]"#.into(),
    );
    shared.insert(
        "hermes.desktop.collapsed-providers".into(),
        r#"["gw-a"]"#.into(),
    );
    shared.insert(
        "hermes.desktop.model-presets".into(),
        r#"{"nous::hermes-4":{"effort":"high","fast":true}}"#.into(),
    );
    shared.insert("hermes.desktop.portalDensity.v1".into(), "compact".into());
    l.project_cache
        .picker
        .set_prefs_for_test(PickerPrefs::from_shared(&shared));

    let mut nous = provider("nous", "Nous", &["hermes-4", "hermes-4-fast"]);
    nous.usage_multipliers.insert("hermes-4".into(), 2.0);
    c.model_catalog = vec![
        provider("gw-b", "Gateway", &["shared"]),
        provider("gw-a", "Gateway", &["shared"]),
        nous,
    ];

    project_models_and_effort(&c, &mut l, &mut ws);
    assert_eq!(l.project_cache.stats.models_misses, 1);
    project_models_and_effort(&c, &mut l, &mut ws);
    assert_eq!(l.project_cache.stats.models_hits, 1);

    let mp = &ws.composer.model_picker;
    assert_eq!(mp.density, ModelPickerDensity::Compact);
    assert_eq!(mp.row_height_px(), 28.0);
    assert_eq!(mp.available_slugs, ["nous", "gw-a", "gw-b"]);
    assert_eq!(mp.favorites, ["gw-b::shared", "gw-a::shared"]);
    assert!(mp.collapsed_providers.contains("gw-a"));
    let meta = mp.row_meta.get("nous::hermes-4").expect("nous meta");
    assert_eq!(meta.tag.as_deref(), Some("2\u{00d7}"));
    assert_eq!(meta.preset_chips, ["HIGH", "FAST"]);
    assert!(l.model_lookup.contains_key("hermes-4-fast"));
    assert_eq!(
        mp.p2.row_caps["nous::hermes-4"].fast_variant_id.as_deref(),
        Some("hermes-4-fast")
    );
    ws.composer.model_filter = "hermes-4-fast".into();
    let matches = ws.composer.filtered_models();
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].id, "hermes-4");
    ws.composer.model_filter.clear();

    // Usage-only update invalidates cache without touching model list.
    c.model_catalog[2].usage = Some(ProviderUsage {
        windows: vec![ProviderUsageWindow {
            label: "5h".into(),
            used_percent: 88.0,
            resets_at: Some(IN_2H.into()),
            scope: None,
        }],
        ..ProviderUsage::default()
    });
    project_models_and_effort(&c, &mut l, &mut ws);
    assert_eq!(l.project_cache.stats.models_misses, 2);

    // Density flip to comfortable (36px) invalidates cache.
    shared.insert(
        "hermes.desktop.portalDensity.v1".into(),
        "comfortable".into(),
    );
    l.project_cache
        .picker
        .set_prefs_for_test(PickerPrefs::from_shared(&shared));
    project_models_and_effort(&c, &mut l, &mut ws);
    assert_eq!(l.project_cache.stats.models_misses, 3);
    assert_eq!(
        ws.composer.model_picker.density,
        ModelPickerDensity::Comfortable
    );
    assert_eq!(ws.composer.model_picker.row_height_px(), 36.0);

    // Keep project_models_catalog deterministic check with explicit now_ms.
    project_models_catalog(&c, &c.default_model, &mut l, &mut ws, NOW_MS);
    let chip = ws
        .composer
        .model_picker
        .chip_for("nous")
        .expect("nous chip");
    assert_eq!(chip.remaining_pct, 12);
    assert_eq!(chip.tone, UsageChipTone::Muted);
}

#[test]
fn provider_usage_chip_thresholds_persistent_expired_stale_limit_and_pool() {
    // 21% remaining -> shown without a reset time or a warning.
    let mut p = provider("claude", "Claude", &["c1"]);
    p.usage = Some(ProviderUsage {
        windows: vec![ProviderUsageWindow {
            label: "5h".into(),
            used_percent: 79.0,
            resets_at: Some(IN_2H.into()),
            scope: None,
        }],
        ..ProviderUsage::default()
    });
    let c21 = compute_provider_usage_chip(&p, NOW_MS).expect("21% chip");
    assert_eq!(
        (c21.label.as_str(), c21.tone),
        ("21% left", UsageChipTone::Muted)
    );
    assert!(!c21.tooltip_lines.iter().any(|l| l.contains("close")));

    // 20% remaining -> muted chip.
    p.usage.as_mut().unwrap().windows[0].used_percent = 80.0;
    let c20 = compute_provider_usage_chip(&p, NOW_MS).expect("20% chip");
    assert_eq!(c20.remaining_pct, 20);
    assert_eq!(c20.tone, UsageChipTone::Muted);
    assert!(c20.label.contains("20% left"));

    // 10% remaining -> warning chip.
    p.usage.as_mut().unwrap().windows[0].used_percent = 90.0;
    let c10 = compute_provider_usage_chip(&p, NOW_MS).expect("10% chip");
    assert_eq!(c10.remaining_pct, 10);
    assert_eq!(c10.tone, UsageChipTone::Warning);

    // Expired reading dropped.
    p.usage.as_mut().unwrap().windows[0].resets_at = Some(PAST_1H.into());
    assert!(compute_provider_usage_chip(&p, NOW_MS).is_none());

    // Stale dated reading rendered muted when unexpired & <= 20% remaining.
    p.usage.as_mut().unwrap().windows.clear();
    p.usage.as_mut().unwrap().last_known = Some(ProviderUsageLastKnown {
        windows: vec![ProviderUsageWindow {
            label: "5h".into(),
            used_percent: 92.0,
            resets_at: Some(IN_2H.into()),
            scope: None,
        }],
        as_of: PAST_10M.into(),
        expires_at: IN_2H.into(),
        reason: LastKnownReason::Failed,
        retry_at: Some(IN_2H.into()),
    });
    let stale = compute_provider_usage_chip(&p, NOW_MS).expect("stale chip");
    assert_eq!(stale.tone, UsageChipTone::Muted);
    assert!(stale.label.contains("as of"));
    assert!(stale.tooltip_lines.iter().any(|l| l.contains("not live")));

    // Expired stale reading dropped.
    p.usage
        .as_mut()
        .unwrap()
        .last_known
        .as_mut()
        .unwrap()
        .expires_at = PAST_10M.into();
    assert!(compute_provider_usage_chip(&p, NOW_MS).is_none());

    // Account limit takes precedence over live windows.
    p.usage.as_mut().unwrap().windows.push(ProviderUsageWindow {
        label: "5h".into(),
        used_percent: 10.0,
        resets_at: Some(IN_2H.into()),
        scope: None,
    });
    p.limit_scope = Some("account".into());
    p.limit_resets_at = Some(IN_2H.into());
    let lim = compute_provider_usage_chip(&p, NOW_MS).expect("limit chip");
    assert_eq!(lim.tone, UsageChipTone::Warning);
    assert!(lim.label.contains("Limited"));

    // Persistent policy shows first window + remaining bar even above 20%.
    let mut pers = provider("copilot", "Copilot", &["cp1"]);
    pers.usage = Some(ProviderUsage {
        display_mode: UsageDisplayMode::Persistent,
        precision: Some(0),
        windows: vec![ProviderUsageWindow {
            label: "Monthly".into(),
            used_percent: 25.0,
            resets_at: Some(IN_2H.into()),
            scope: None,
        }],
        model_shares: vec![ProviderUsageShare {
            model_id: "cp1".into(),
            percent: 60.0,
        }],
        ..ProviderUsage::default()
    });
    let pc = compute_provider_usage_chip(&pers, NOW_MS).expect("persistent chip");
    assert!(pc.persistent);
    assert_eq!(pc.remaining_pct, 75);
    assert_eq!(pc.tone, UsageChipTone::Success);
    assert_eq!(pc.label, "75% remaining");
    assert!(pc.tooltip_lines.iter().any(|l| l.contains("60%")));

    // Pool renders per-account bars (never an average) and takes precedence.
    let mut pool = provider("codex", "Codex", &["m1"]);
    pool.usage = Some(ProviderUsage {
        accounts: vec![
            ProviderUsageAccount {
                id: "a1".into(),
                label: "Work".into(),
                state: PoolAccountState::Ready,
                windows: vec![ProviderUsageWindow {
                    label: "5h".into(),
                    used_percent: 20.0,
                    resets_at: Some(IN_2H.into()),
                    scope: None,
                }],
                resets_at: None,
            },
            ProviderUsageAccount {
                id: "a2".into(),
                label: "Personal".into(),
                state: PoolAccountState::Limited,
                windows: vec![],
                resets_at: Some(IN_2H.into()),
            },
        ],
        ..ProviderUsage::default()
    });
    let pool_c = compute_provider_usage_chip(&pool, NOW_MS).expect("pool chip");
    assert_eq!(pool_c.label, "1/2 accounts limited");
    assert_eq!(pool_c.pool_accounts.len(), 2);
    assert_eq!(pool_c.pool_accounts[0].remaining_pct, 80);
    assert!(pool_c.pool_accounts[1].limited);
    assert_eq!(pool_c.pool_accounts[1].remaining_pct, 0);
}

#[test]
fn plan_chip_thresholds_and_no_plan_toggle_hide() {
    assert_eq!(plan_usage_tone(4_999), PlanUsageTone::Normal);
    assert_eq!(plan_usage_tone(5_000), PlanUsageTone::Warning);
    assert_eq!(plan_usage_tone(7_999), PlanUsageTone::Warning);
    assert_eq!(plan_usage_tone(8_000), PlanUsageTone::Danger);

    let theme = Theme::dark();
    let base = theme.text_primary();
    let warn = PlanUsageMeta {
        used_bp: Some(5_000),
        resets_at_ms: Some(NOW_MS + 7_200_000),
        now_ms: NOW_MS,
    };
    let danger = PlanUsageMeta {
        used_bp: Some(8_000),
        resets_at_ms: None,
        now_ms: NOW_MS,
    };
    assert_eq!(
        plan_usage_fg("Today 50%", Some(&warn), base, &theme),
        theme.status_warning()
    );
    assert_eq!(
        plan_usage_fg("Today 80%", Some(&danger), base, &theme),
        theme.status_danger()
    );
    assert_eq!(
        plan_usage_tooltip(5_000, Some(NOW_MS + 7_200_000), NOW_MS),
        "50% of your plan's usage used · resets in 2h · open Billing"
    );

    let empty = StatusBarModel::default();
    assert!(
        status_bar_menu_items(&empty)
            .iter()
            .all(|s| s.id != "plan-usage")
    );
    let with_plan = StatusBarModel {
        plan_usage: Some("Today 12%".into()),
        ..StatusBarModel::default()
    };
    assert!(
        status_bar_menu_items(&with_plan)
            .iter()
            .any(|s| s.id == "plan-usage")
    );
}

/// Regression: UTF-8 model ID `éabcd` must not panic on `-fast` suffix.
#[test]
fn collapse_utf8_model_id_does_not_panic() {
    let fams = collapse_model_families("custom", &["\u{00e9}abcd".into(), "\u{00e9}-900k".into()]);
    assert_eq!(fams.len(), 2);
    assert_eq!(fams[0].id, "\u{00e9}abcd");
    assert_eq!(fams[1].id, "\u{00e9}-900k");
    let single = collapse_model_families("custom", &["\u{00e9}abcd".into()]);
    assert_eq!(single.len(), 1);
    assert_eq!(single[0].id, "\u{00e9}abcd");
}

/// The active context variant stays exact while its family owns the checkmark.
#[test]
fn active_context_variant_preserved_on_idle_enter_and_family_search() {
    use wings_protocol::core::Model;
    let (mut c, mut l, mut ws) = seed();
    c.model_catalog = vec![provider("nous", "Nous", &["hermes-4", "hermes-4-900k"])];
    let active = Model {
        provider: "nous".into(),
        model: "hermes-4-900k".into(),
    };
    project_models_catalog(&c, &active, &mut l, &mut ws, NOW_MS);
    assert_eq!(ws.composer.available_models.len(), 1);
    assert!(ws.composer.available_models[0].is_selected);
    assert_eq!(
        ws.composer.active_model_selection(),
        Some((Some("nous".into()), "hermes-4-900k".into()))
    );
    ws.composer.model_filter = "900k".into();
    let checked_search = ws.composer.filtered_models();
    assert_eq!(checked_search.len(), 1);
    assert_eq!(checked_search[0].id, "hermes-4");
    assert!(checked_search[0].is_selected);
    assert_eq!(
        ws.composer.model_picker.row_meta["nous::hermes-4"]
            .active_variant_id
            .as_deref(),
        Some("hermes-4-900k")
    );
}

#[test]
fn phase2_custom_merge_gates_expired_split_and_nous_notices() {
    use wings_composer::model::ModelRowTagTone;
    use wings_protocol::core::picker_usage::{PlanUsage, PlanUsageGauge};
    use wings_protocol::core::types::ModelTaskRank;
    use wings_protocol::core::{Model, ModelCaps, Tab};

    assert!(super::is_picker_pref_key("hermes.desktop.custom-models"));
    assert!(super::is_picker_pref_key(
        "hermes.desktop.modelPicker.recents.v1"
    ));

    let (mut c, mut l, mut ws) = seed();
    let mut tab = Tab::default();
    tab.chat.model = Model {
        provider: "nous".into(),
        model: "h4".into(),
    };
    c.tabs = vec![tab];

    let mut shared = SharedUiPrefs::new();
    shared.insert(
        "hermes.desktop.custom-models".into(),
        r#"[{"provider":"nous","model":"nous/custom-1"},{"provider":"moa","model":"skip-me"}]"#
            .into(),
    );
    shared.insert(
        "hermes.desktop.favorite-models".into(),
        r#"["codex::gpt-5","nous::h4"]"#.into(),
    );
    l.project_cache
        .picker
        .set_prefs_for_test(PickerPrefs::from_shared(&shared));

    let mut nous = provider("nous", "Nous", &["h4", "h4-free:free", "h4-lim"]);
    nous.usage_basis_name = Some("Hermes 4 Mini".into());
    nous.usage_multipliers.insert("h4".into(), 20.0);
    nous.limit_scope = Some("models".into());
    nous.model_limits.insert("h4-lim".into(), IN_2H.into());
    nous.task_ranks.insert(
        "h4".into(),
        ModelTaskRank {
            coding: Some(1.5),
            everyday: Some(3.0),
        },
    );
    nous.capabilities.insert(
        "h4".into(),
        ModelCaps {
            reasoning: true,
            can_disable_reasoning: true,
            persistent_reasoning: false,
            reasoning_efforts: vec!["low".into(), "high".into(), "persistent".into()],
            fast: true,
            ..ModelCaps::default()
        },
    );
    nous.plan_usage = Some(PlanUsage {
        kind: "usage_window".into(),
        credits_pay: false,
        credits_pay_known: Some(false),
        featured_model_ids: vec!["h4".into()],
        gauges: vec![PlanUsageGauge {
            label: "Daily".into(),
            left_fraction: 0.0,
            resets_at_ms: Some(NOW_MS + 7_200_000),
            scope: Some("all".into()),
            ..PlanUsageGauge::default()
        }],
        ..PlanUsage::default()
    });
    let mut codex = provider("codex", "Codex", &["gpt-5"]);
    codex.reauth_required = true;
    codex.reauth_email = Some("ops@example.test".into());
    let local = provider("llamacpp", "Llama.cpp", &["local-q4"]);
    let moa = provider("moa", "MoA", &["mix-1"]);
    c.model_catalog = vec![nous, codex, local, moa];

    project_models_and_effort(&c, &mut l, &mut ws);
    let mp = &ws.composer.model_picker;
    // Draft is pinned -> follow-default offered.
    assert!(mp.p2.can_follow_default);
    // Expired provider split out and its favorite removed.
    assert_eq!(mp.p2.expired_providers.len(), 1);
    assert_eq!(mp.p2.expired_providers[0].slug, "codex");
    assert_eq!(mp.favorites, ["nous::h4"]);
    // Models on the gateway's machine are listed; custom model merged into `nous`, skipped on `moa`.
    assert!(mp.available_slugs.iter().any(|s| s == "llamacpp"));
    assert!(
        ws.composer
            .available_models
            .iter()
            .any(|m| m.id == "nous/custom-1")
    );
    assert!(
        ws.composer
            .available_models
            .iter()
            .all(|m| m.id != "skip-me")
    );
    // Row metadata: multiplier tone, free tag, plan block dimming, ranks, caps without persistent.
    let m_h4 = mp.meta_for("nous", "h4").expect("h4 meta");
    assert_eq!(m_h4.tag.as_deref(), Some("20\u{00d7}"));
    assert_eq!(m_h4.tag_tone, ModelRowTagTone::Warning);
    assert!(m_h4.dimmed);
    assert_eq!(m_h4.coding_rank_milli, Some(1_500));
    let m_free = mp.meta_for("nous", "h4-free:free").expect("free meta");
    assert_eq!(m_free.tag.as_deref(), Some("free"));
    assert_eq!(m_free.tag_tone, ModelRowTagTone::Success);
    assert!(!m_free.dimmed);
    let caps = &mp.p2.row_caps["nous::h4"];
    assert_eq!(caps.declared_effort_choices().len(), 2);
    // Nous notice has limit line (wait) and basis line.
    let notice = &mp.p2.provider_notices["nous"];
    assert!(notice.limit_is_wait);
    assert!(
        notice
            .limit_line
            .as_deref()
            .unwrap()
            .contains("Daily limit reached")
    );
    assert_eq!(
        notice.basis_line.as_deref(),
        Some("1\u{00d7} = Hermes 4 Mini")
    );
    // Hiding local models + excluding MoA updates projected providers.
    ws.composer.model_picker.p2.hide_local_models = true;
    ws.composer.model_picker.p2.exclude_moa = true;
    project_models_catalog(&c, &Model::default(), &mut l, &mut ws, NOW_MS);
    assert!(
        ws.composer
            .model_picker
            .available_slugs
            .iter()
            .all(|s| s != "llamacpp")
    );
    assert!(
        ws.composer
            .model_picker
            .available_slugs
            .iter()
            .all(|s| s != "moa")
    );
}

/// Cold open usage fetch, inactive/active preset save & rollback, and custom/recent persistence.
#[gpui::test]
fn cold_open_fetches_usage_and_presets_rollback_on_failure(cx: &mut gpui::TestAppContext) {
    use gpui::{BorrowAppContext, VisualTestContext};
    use wings_composer::model::{ComposerAction as CA, ComposerMenu, PickerAction, RowPresetPatch};
    use wings_protocol::api::{Command, Event};
    use wings_protocol::core::{Model, Phase, Tab};

    use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
    use crate::workspace::{ConnectionMode as CM, WingsWorkspace as Ws};
    use crate::{RuntimeOptions, install_test_guards};

    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let win =
        cx.add_window(|_, cx| Ws::from_loaded(LoadedWorkspace::empty(None), CM::Fixture, opts, cx));
    let mut vcx = VisualTestContext::from_window(win.into(), cx);

    win.update(&mut vcx, |ws, _, cx| {
        let (tx, mut rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        let mut tab = Tab::default();
        tab.binding = 7;
        tab.chat.id = "sess-1".into();
        tab.chat.model = Model {
            provider: "nous".into(),
            model: "h4-alt".into(),
        };
        client.tabs = vec![tab];
        cx.set_global(Pcg(client));
        ws.connection_mode = CM::Connected;
        ws.live.active_effort_binding = Some(7);

        // Cold open while catalog is still empty -> declined now, stays pending.
        ws.workspace.composer.open_menu = ComposerMenu::Model;
        super::on_model_picker_open(ws, cx);
        assert!(!cx.global::<Pcg>().0.picker_usage_loading());

        // Catalog arrives with an on-demand provider -> sync_picker_lifecycle fires usage fetch.
        cx.update_global::<Pcg, _>(|g, _| {
            let mut p = provider("nous", "Nous", &["h4", "h4-alt"]);
            p.usage = Some(ProviderUsage {
                on_demand: true,
                display_mode: UsageDisplayMode::Persistent,
                ..ProviderUsage::default()
            });
            g.0.model_catalog = vec![p];
        });
        super::sync_picker_lifecycle(ws, cx);
        assert!(cx.global::<Pcg>().0.picker_usage_loading());

        // Escape (DismissMenu without close hook) + reopen retires previous usage request.
        let prev_pending = cx.global::<Pcg>().0.picker_usage_loading();
        assert!(prev_pending);
        ws.workspace.composer.open_menu = ComposerMenu::Model;
        super::on_model_picker_open(ws, cx);
        assert!(cx.global::<Pcg>().0.picker_usage_loading());

        // Inactive preset save persists without switching active model.
        ws.workspace.composer.model_picker.slug_grouped = true;
        ws.workspace.composer.model_id = "h4".into();
        assert!(super::handle_picker_action(
            ws,
            CA::Picker(PickerAction::SetRowPreset {
                provider: "nous".into(),
                id: "h4-alt".into(),
                active: false,
                patch: RowPresetPatch {
                    effort: Some(Some("high".into())),
                    ..RowPresetPatch::default()
                },
            }),
            cx,
        ));
        assert_eq!(ws.workspace.composer.model_id, "h4");
        assert_eq!(
            ws.live.project_cache.picker.prefs.presets["nous::h4-alt"]
                .effort
                .as_deref(),
            Some("high")
        );

        // Active preset edit rolls back to previous value when gateway reports an error.
        assert!(super::handle_picker_action(
            ws,
            CA::Picker(PickerAction::SetRowPreset {
                provider: "nous".into(),
                id: "h4-alt".into(),
                active: true,
                patch: RowPresetPatch {
                    effort: Some(Some("low".into())),
                    ..RowPresetPatch::default()
                },
            }),
            cx,
        ));
        assert_eq!(
            ws.live.project_cache.picker.prefs.presets["nous::h4-alt"]
                .effort
                .as_deref(),
            Some("low")
        );
        let eff_rpc_id = std::iter::from_fn(|| rx.try_recv().ok())
            .find_map(|cmd| match cmd {
                Command::Rpc { id, method, params }
                    if method == "session.mutate" && params["operation"] == "reasoning" =>
                {
                    Some(id)
                }
                _ => None,
            })
            .expect("effort RPC dispatched");
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: eff_rpc_id,
                result: Err("effort write failed".into()),
            });
        });
        super::sync_picker_lifecycle(ws, cx);
        assert_eq!(
            ws.live.project_cache.picker.prefs.presets["nous::h4-alt"]
                .effort
                .as_deref(),
            Some("high")
        );

        // Custom submit + selection on an unsaved draft commits custom model and recent entry.
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.tabs[0].chat.id.clear();
            g.0.tabs[0].error.clear();
        });
        assert!(super::handle_picker_action(
            ws,
            CA::Picker(PickerAction::SubmitCustomModel {
                provider: "nous".into(),
                id: "nous/user-custom".into(),
            }),
            cx,
        ));
        assert!(
            ws.live.project_cache.picker.prefs.custom_models.is_empty(),
            "custom model stays staged until model selection succeeds"
        );
        ws.handle_composer_action(
            CA::SelectModelFrom {
                provider: "nous".into(),
                id: "nous/user-custom".into(),
            },
            cx,
        );
        assert!(
            ws.live
                .project_cache
                .picker
                .prefs
                .custom_models
                .iter()
                .any(|c| c.provider == "nous" && c.model == "nous/user-custom")
        );
        assert_eq!(
            ws.live
                .project_cache
                .picker
                .prefs
                .recent_models
                .first()
                .map(|r| r.key.as_str()),
            Some("nous::nous/user-custom")
        );
    })
    .unwrap();
}
