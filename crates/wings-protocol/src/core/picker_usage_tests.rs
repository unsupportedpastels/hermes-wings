//! Deterministic unit tests for `picker_usage`, cross-tab scoping, and `Eap` casing.

use serde_json::{Value, json};
use tokio::sync::mpsc::unbounded_channel;

use crate::api::{Command, Connection, Event};
use crate::core::model_label::display_model_name;
use crate::core::picker_usage::{
    LastKnownReason, PoolAccountState, UsageDisplayMode, format_reset_utc, parse_usage_iso_ms,
};
use crate::core::{Chat, Client, Model, Phase};

fn online_client() -> (Client, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    let (tx, rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    c.test_set_profile("default");
    (c, rx)
}

fn drain_rpcs(rx: &mut tokio::sync::mpsc::UnboundedReceiver<Command>) -> Vec<(u64, String, Value)> {
    let mut out = Vec::new();
    while let Ok(Command::Rpc { id, method, params }) = rx.try_recv() {
        out.push((id, method, params));
    }
    out
}

#[test]
fn typed_catalog_parses_usage_policy_pools_stale_shares_and_plan_metadata() {
    let (mut c, _rx) = online_client();
    c.apply_models_catalog(&json!({
        "profile": "default",
        "providers": [
            {
                "slug": "nous",
                "name": "Nous",
                "authenticated": true,
                "is_user_defined": false,
                "pricing_pending": true,
                "models": ["hermes-4", "hermes-4-free"],
                "usage_multipliers": {"hermes-4": 2.5},
                "usage_basis": "hermes-4-mini",
                "usage_basis_name": "Hermes 4 Mini",
                "usage_free_models": ["hermes-4-free"],
                "plan_usage": {
                    "kind": "usage_window",
                    "plan": "pro",
                    "paused_reason": "quota_hit",
                    "credits_pay": true,
                    "subscription_model_ids": ["hermes-4"],
                    "featured_model_ids": ["hermes-4"],
                    "gauges": [{"label": "day", "left_fraction": 0.4, "style": "yellow", "resets_at_ms": 9_000_000, "scope": "all", "title": "Daily"}]
                }
            },
            {
                "slug": "pool-prov",
                "name": "Pooled",
                "models": ["m1"],
                "usage": {
                    "accounts": [
                        {"id": "a1", "label": "Work", "state": "ready", "windows": [{"label": "5h", "used_percent": 25.0, "scope": "account"}]},
                        {"id": "a2", "label": "Personal", "state": "limited", "resets_at": "2026-06-01T12:00:00Z"},
                        {"id": "a3", "state": "unavailable"},
                        {"id": "a4", "state": "unknown"}
                    ]
                }
            },
            {
                "slug": "stale-prov",
                "name": "Stale",
                "models": ["m1"],
                "usage": {
                    "windows": [],
                    "last_known": {
                        "windows": [{"label": "Session", "used_percent": 85.0, "scope": "model"}],
                        "as_of": "2026-06-01T10:00:00Z",
                        "expires_at": "2026-06-01T11:00:00Z",
                        "retry_at": "2026-06-01T10:05:00Z",
                        "reason": "throttled"
                    }
                }
            },
            {
                "slug": "ondemand-prov",
                "name": "On Demand",
                "models": ["m1"],
                "usage": {
                    "on_demand": true,
                    "display_mode": "persistent",
                    "precision": 0,
                    "warn_used_percent": 75.0,
                    "danger_used_percent": 90.0,
                    "show_unavailable": true,
                    "summary_label": "Monthly Pool"
                }
            }
        ]
    }));

    let nous = &c.model_catalog[0];
    assert_eq!(nous.authenticated, Some(true));
    assert!(!nous.is_user_defined && nous.pricing_pending);
    assert_eq!(nous.usage_basis.as_deref(), Some("hermes-4-mini"));
    assert_eq!(nous.usage_basis_name.as_deref(), Some("Hermes 4 Mini"));
    assert_eq!(nous.usage_free_models, ["hermes-4-free"]);
    assert_eq!(nous.usage_multipliers.get("hermes-4"), Some(&2.5));
    let plan = nous.plan_usage.as_ref().expect("plan_usage");
    assert_eq!(plan.kind, "usage_window");
    assert_eq!(plan.plan.as_deref(), Some("pro"));
    assert_eq!(plan.paused_reason.as_deref(), Some("quota_hit"));
    assert!(plan.credits_pay);
    assert_eq!(plan.gauges.len(), 1);
    assert_eq!(plan.gauges[0].scope.as_deref(), Some("all"));

    let pool = c.model_catalog[1].usage.as_ref().expect("pool usage");
    assert_eq!(pool.accounts.len(), 4);
    assert_eq!(pool.accounts[0].state, PoolAccountState::Ready);
    assert_eq!(
        pool.accounts[0].windows[0].scope.as_deref(),
        Some("account")
    );
    assert_eq!(pool.accounts[1].state, PoolAccountState::Limited);
    assert_eq!(pool.accounts[2].state, PoolAccountState::Unavailable);
    assert_eq!(pool.accounts[3].state, PoolAccountState::Unknown);
    assert!(!c.model_catalog[1].is_single_account());

    let stale = c.model_catalog[2]
        .usage
        .as_ref()
        .and_then(|u| u.last_known.as_ref())
        .expect("last_known");
    assert_eq!(stale.reason, LastKnownReason::Throttled);
    assert_eq!(stale.windows[0].scope.as_deref(), Some("model"));
    assert_eq!(stale.retry_at.as_deref(), Some("2026-06-01T10:05:00Z"));

    let od = &c.model_catalog[3];
    assert!(od.is_on_demand_usage() && od.has_persistent_usage());
    let u = od.usage.as_ref().unwrap();
    assert_eq!(u.display_mode, UsageDisplayMode::Persistent);
    assert_eq!(u.precision, Some(0));
    assert_eq!(u.warn_used_percent, Some(75.0));
    assert_eq!(u.danger_used_percent, Some(90.0));
    assert_eq!(u.summary_label.as_deref(), Some("Monthly Pool"));
}

#[test]
fn picker_usage_merges_by_slug_without_wiping_catalog_and_leaves_missing_blank() {
    let (mut c, mut rx) = online_client();
    // Without on_demand rows, load_picker_usage does not send an RPC.
    c.apply_models_catalog(&json!({
        "providers": [{"slug": "plain", "name": "Plain", "models": ["p1"]}]
    }));
    assert!(!c.load_picker_usage());
    assert!(drain_rpcs(&mut rx).is_empty());

    // Add two on-demand providers + one ordinary provider.
    c.apply_models_catalog(&json!({
        "providers": [
            {"slug": "plain", "name": "Plain", "models": ["p1", "p2"]},
            {
                "slug": "alpha",
                "name": "Alpha",
                "models": ["a1", "a2"],
                "usage": {
                    "on_demand": true,
                    "display_mode": "persistent",
                    "precision": 0,
                    "warn_used_percent": 70.0,
                    "danger_used_percent": 90.0,
                    "summary_label": "Alpha Pool"
                }
            },
            {
                "slug": "beta",
                "name": "Beta",
                "models": ["b1"],
                "usage": {"on_demand": true, "display_mode": "persistent"}
            }
        ]
    }));
    let rev_before = c.picker_usage_revision();
    c.chat.id = "sess-42".into();
    assert!(c.load_picker_usage());
    assert!(c.picker_usage_loading());
    // Duplicate load while in flight is a no-op.
    assert!(!c.load_picker_usage());
    let rpcs = drain_rpcs(&mut rx);
    assert_eq!(rpcs.len(), 1);
    let (rpc_id, ref method, ref params) = rpcs[0];
    assert_eq!(method, "model.options");
    assert_eq!(params["picker_usage"], json!(true));
    assert_eq!(params["explicit_only"], json!(true));
    assert_eq!(params["session_id"], json!("sess-42"));

    // Usage-only reply with empty `models` and `beta` omitted.
    c.event(Event::Result {
        id: rpc_id,
        result: Ok(json!({
            "providers": [
                {
                    "slug": "alpha",
                    "name": "Alpha",
                    "models": [],
                    "usage": {
                        "on_demand": true,
                        "unavailable": false,
                        "windows": [{"label": "Month", "used_percent": 32.0}],
                        "model_shares": [{"model_id": "a1", "percent": 80.0}]
                    }
                }
            ]
        })),
    });
    assert!(!c.picker_usage_loading());
    assert!(c.picker_usage_revision() > rev_before);
    // Catalog models are never wiped!
    assert_eq!(c.model_catalog.len(), 3);
    assert_eq!(c.model_catalog[0].models, ["p1", "p2"]);
    assert_eq!(c.model_catalog[1].models, ["a1", "a2"]);
    assert_eq!(c.model_catalog[2].models, ["b1"]);
    assert_eq!(c.models.len(), 5);

    let alpha_u = c.model_catalog[1].usage.as_ref().unwrap();
    assert!(!alpha_u.unavailable && alpha_u.on_demand);
    assert_eq!(alpha_u.display_mode, UsageDisplayMode::Persistent);
    assert_eq!(alpha_u.precision, Some(0));
    assert_eq!(alpha_u.summary_label.as_deref(), Some("Alpha Pool"));
    assert_eq!(alpha_u.windows.len(), 1);
    assert_eq!(alpha_u.windows[0].used_percent, 32.0);
    assert_eq!(alpha_u.model_shares.len(), 1);

    // An omitted on-demand row has no reading, but its read did not fail.
    let beta_u = c.model_catalog[2].usage.as_ref().unwrap();
    assert!(!beta_u.unavailable && beta_u.windows.is_empty());

    // Failed picker_usage RPC marks all on-demand rows unavailable without setting `client.error`.
    assert!(c.load_picker_usage());
    let fail_id = drain_rpcs(&mut rx)[0].0;
    c.event(Event::Result {
        id: fail_id,
        result: Err("upstream timeout".into()),
    });
    assert!(c.error.is_empty());
    let alpha_after = c.model_catalog[1].usage.as_ref().unwrap();
    assert!(alpha_after.unavailable && alpha_after.windows.is_empty());
    assert_eq!(c.model_catalog[1].models, ["a1", "a2"]);

    // Closing the picker discards a late reply.
    assert!(c.load_picker_usage());
    let late_id = drain_rpcs(&mut rx)[0].0;
    c.close_picker_usage();
    c.event(Event::Result {
        id: late_id,
        result: Ok(json!({
            "providers": [{
                "slug": "alpha",
                "models": [],
                "usage": {"unavailable": false, "windows": [{"label": "Month", "used_percent": 1.0}]}
            }]
        })),
    });
    assert!(c.model_catalog[1].usage.as_ref().unwrap().unavailable);
}

/// A chat at `own`, with the menu open and its usage read answered with no login at all.
fn empty_answer(own: &str, busy: bool) -> (Client, Vec<(u64, String, Value)>) {
    let (mut c, mut rx) = online_client();
    c.apply_models_catalog(&json!({"providers": [
        {"slug": "acme", "models": ["a1"]},
        {"slug": "ultra", "models": ["u1"],
         "usage": {"on_demand": true, "display_mode": "persistent"}}
    ]}));
    c.chat.id = "s".into();
    c.chat.model.provider = own.into();
    c.chat.busy = busy;
    assert!(c.load_picker_usage());
    let id = drain_rpcs(&mut rx)[0].0;
    c.event(Event::Result {
        id,
        result: Ok(json!({"providers": []})),
    });
    (c, drain_rpcs(&mut rx))
}

#[test]
fn picker_usage_is_asked_without_the_chat_only_if_no_own_login_can_be_meant() {
    let (mut c, sent) = empty_answer("Acme", false);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].2["picker_usage"], json!(true));
    assert!(sent[0].2.get("session_id").is_none());
    // The second answer ends it, whatever it says.
    c.event(Event::Result {
        id: sent[0].0,
        result: Ok(json!({"providers": []})),
    });
    assert!(!c.picker_usage_loading());
    assert!(!c.model_catalog[1].usage.as_ref().unwrap().unavailable);

    // An answer for another agent is no answer, and no failure either.
    let (mut c, sent) = empty_answer("acme", false);
    let ultra = json!([{"slug": "ultra", "usage": {"on_demand": true,
        "windows": [{"label": "Month", "used_percent": 1.0}]}}]);
    c.event(Event::Result {
        id: sent[0].0,
        result: Ok(json!({"profile": "other", "providers": ultra})),
    });
    let usage = c.model_catalog[1].usage.as_ref().unwrap();
    assert!(!usage.unavailable && usage.windows.is_empty());

    // The left-out login can be the chat's own: it is, its agent runs, or nobody knows.
    for (own, busy) in [
        ("ultra", false),
        ("acme", true),
        ("", false),
        ("gone", false),
    ] {
        let (c, sent) = empty_answer(own, busy);
        assert!(sent.is_empty(), "{own} {busy}");
        let usage = c.model_catalog[1].usage.as_ref().unwrap();
        assert!(!usage.unavailable && usage.windows.is_empty());
    }
}

#[test]
fn cross_tab_catalog_refresh_does_not_overwrite_sibling_route_allowance() {
    let (mut c, mut rx) = online_client();
    c.connect(Connection {
        url: "wss://example.invalid/api/ws".into(),
        profile: "default".into(),
        ..Default::default()
    });
    let _ = rx.try_recv();
    c.phase = Phase::Online;
    c.chat = Chat::snapshot(&json!({"session_id": "s-codex"}));
    c.chat.model = Model {
        provider: "openai-codex".into(),
        model: "gpt-6".into(),
    };
    c.binding = 1;
    let tab_codex = c.view_id;

    c.new_tab();
    c.chat = Chat::snapshot(&json!({"session_id": "s-claude"}));
    c.chat.model = Model {
        provider: "anthropic".into(),
        model: "claude-sonnet-5".into(),
    };
    c.binding = 2;
    let tab_claude = c.view_id;

    // Seed anthropic tab's allowance via its own session-scoped load.
    c.load_models_refresh(true);
    let claude_rpc = drain_rpcs(&mut rx)
        .into_iter()
        .find(|(_, m, _)| m == "model.options")
        .unwrap()
        .0;
    c.event(Event::Result {
        id: claude_rpc,
        result: Ok(json!({
            "profile": "default",
            "provider": "anthropic",
            "providers": [
                {"slug": "anthropic", "name": "Anthropic", "models": ["claude-sonnet-5"],
                 "usage": {"windows": [{"label": "Session", "used_percent": 40.0}]}},
                {"slug": "nous", "name": "Nous", "models": ["hermes-4"],
                 "plan_usage": {"kind": "usage_window", "gauges": [{"label": "day", "left_fraction": 0.5}]}}
            ]
        })),
    });
    assert_eq!(
        c.status_metrics_for(tab_claude)
            .route_allowance
            .as_ref()
            .map(|r| r.provider.as_str()),
        Some("Anthropic")
    );

    // Switch to codex tab and refresh its catalog.
    c.select(0);
    c.load_models_refresh(true);
    let codex_rpc = drain_rpcs(&mut rx)
        .into_iter()
        .find(|(_, m, _)| m == "model.options")
        .unwrap()
        .0;
    c.event(Event::Result {
        id: codex_rpc,
        result: Ok(json!({
            "profile": "default",
            "provider": "openai-codex",
            "providers": [
                {"slug": "openai-codex", "name": "Codex", "models": ["gpt-6"],
                 "usage": {"windows": [{"label": "5h", "used_percent": 82.0}]}},
                {"slug": "nous", "name": "Nous", "models": ["hermes-4"],
                 "plan_usage": {"kind": "usage_window", "gauges": [{"label": "day", "left_fraction": 0.25}]}}
            ]
        })),
    });
    // Codex tab received Codex allowance; sibling Anthropic tab retained Anthropic allowance!
    assert_eq!(
        c.status_metrics_for(tab_codex)
            .route_allowance
            .as_ref()
            .map(|r| r.provider.as_str()),
        Some("Codex")
    );
    assert_eq!(
        c.status_metrics_for(tab_claude)
            .route_allowance
            .as_ref()
            .map(|r| r.provider.as_str()),
        Some("Anthropic")
    );
    // Shared Nous plan fallback updated on both tabs without clobbering Anthropic route allowance.
    assert_eq!(
        c.status_metrics_for(tab_claude).plan_label.as_deref(),
        Some("Today 75%")
    );
    assert_eq!(
        c.status_metrics_for(tab_codex).plan_label.as_deref(),
        Some("Today 75%")
    );
}

#[test]
fn suffix_casing_and_utc_reset_formatting_match_contract() {
    assert_eq!(
        display_model_name("google/gemini-9-sample-m-dev"),
        "Gemini 9 Sample M Dev"
    );
    assert_eq!(
        display_model_name("gemini-9-sample-m-dev"),
        "Gemini 9 Sample M Dev"
    );
    let now = parse_usage_iso_ms("2026-06-01T14:00:00Z").unwrap();
    let same_day = parse_usage_iso_ms("2026-06-01T16:30:00Z").unwrap();
    let next_day = parse_usage_iso_ms("2026-06-03T09:05:00Z").unwrap();
    assert_eq!(format_reset_utc(same_day, now).as_deref(), Some("4:30 PM"));
    assert_eq!(
        format_reset_utc(next_day, now).as_deref(),
        Some("Jun 3, 9:05 AM")
    );
}

#[test]
fn phase2_metadata_reauth_ranks_persistent_and_plan_helpers() {
    use super::{
        PlanLimitMode, UsageMultiplierTone, format_usage_multiplier, is_valid_custom_model_slug,
        parse_provider_extras, plan_blocks_model, plan_limit, plan_paused_warning,
        plan_usage_basis, usage_multiplier_tone,
    };
    use crate::core::types::CatalogProvider;

    let mut cat = CatalogProvider {
        slug: "nous".into(),
        name: "Nous".into(),
        models: vec!["h4".into(), "h4-free:free".into(), "h4-sub".into()],
        ..CatalogProvider::default()
    };
    let raw = json!({
        "reauth_required": true,
        "reauth_email": "ops@example.test",
        "usage_basis_name": "Hermes 4 Mini",
        "usage_multipliers": { "h4": 15.0, "h4-low": 0.04, "h4-one": 1.0 },
        "taskRanks": {
            "h4": { "coding": 2.0, "everyday": 5.5 },
            "bad": { "coding": -1.0 }
        },
        "capabilities": {
            "h4": { "reasoning": true, "persistent_reasoning": true, "reasoning_efforts": ["low", "high"] }
        },
        "plan_usage": {
            "kind": "usage_window",
            "credits_pay": false,
            "subscription_model_ids": ["h4-sub"],
            "featured_model_ids": ["h4"],
            "gauges": [
                { "label": "Top", "left_fraction": 0.0, "scope": "top_tier", "resets_at_ms": 1000 },
                { "label": "Daily", "left_fraction": 0.0, "scope": "all", "resets_at_ms": 2000 }
            ]
        }
    });
    parse_provider_extras(&mut cat, &raw);
    assert!(cat.reauth_required);
    assert_eq!(cat.reauth_email.as_deref(), Some("ops@example.test"));
    assert!(cat.capabilities["h4"].persistent_reasoning);
    assert_eq!(cat.task_ranks["h4"].coding, Some(2.0));
    assert_eq!(cat.task_ranks["h4"].everyday, Some(5.5));
    assert!(!cat.task_ranks.contains_key("bad"));
    assert_eq!(
        cat.plan_usage.as_ref().unwrap().credits_pay_known,
        Some(false)
    );

    assert_eq!(plan_paused_warning(&cat), None);
    let lim = plan_limit(&cat).expect("all gauge full");
    assert_eq!(lim.label, "Daily");
    assert_eq!(lim.resets_at_ms, Some(2000));
    assert_eq!(lim.mode, PlanLimitMode::Wait);
    assert!(plan_blocks_model(&cat, "h4"));
    assert!(!plan_blocks_model(&cat, "h4-free:free"));
    assert!(!plan_blocks_model(&cat, "h4-sub"));
    assert_eq!(
        plan_usage_basis(&cat, &["h4"]).as_deref(),
        Some("Hermes 4 Mini")
    );
    assert_eq!(plan_usage_basis(&cat, &["h4-free:free"]), None);

    cat.plan_usage.as_mut().unwrap().credits_pay = true;
    cat.plan_usage.as_mut().unwrap().credits_pay_known = Some(true);
    assert!(!plan_blocks_model(&cat, "h4"));
    assert_eq!(plan_limit(&cat).unwrap().mode, PlanLimitMode::Credits);

    cat.plan_usage.as_mut().unwrap().paused_reason = Some("payment_past_due".into());
    assert_eq!(plan_paused_warning(&cat), Some("paused: renewal unpaid"));
    assert_eq!(plan_limit(&cat), None);

    assert_eq!(format_usage_multiplier(0.04), "<0.1\u{00d7}");
    assert_eq!(format_usage_multiplier(2.0), "2\u{00d7}");
    assert_eq!(format_usage_multiplier(1.45), "1.5\u{00d7}");
    assert_eq!(usage_multiplier_tone(2.0), UsageMultiplierTone::Low);
    assert_eq!(usage_multiplier_tone(15.0), UsageMultiplierTone::Mid);
    assert_eq!(usage_multiplier_tone(50.0), UsageMultiplierTone::High);

    assert!(is_valid_custom_model_slug("openai/gpt-5"));
    assert!(is_valid_custom_model_slug("  my-model_1.2  "));
    assert!(!is_valid_custom_model_slug("   "));
    assert!(!is_valid_custom_model_slug("has space"));
    assert!(!is_valid_custom_model_slug("bad\nid"));
    assert!(!is_valid_custom_model_slug(&"a".repeat(257)));
}
