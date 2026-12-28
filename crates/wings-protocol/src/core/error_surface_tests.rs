use super::ErrorAction as A;
use super::*;
use serde_json::json;

/// Layer, code, retryable, then the main and the second button.
type Case = (&'static str, &'static str, bool, Option<A>, Option<A>);

const NOW: i64 = 1_800_000_000_000;

fn surface(layer: &str, code: &str, retryable: bool) -> ErrorSurface {
    ErrorSurface::parse(
        &json!({"layer": layer, "code": code, "retryable": retryable, "provider": "openrouter"}),
        "",
    )
    .unwrap()
}

fn pair(s: &ErrorSurface) -> (Option<A>, Option<A>) {
    let a = s.actions(NOW);
    (a.primary, a.secondary)
}

#[test]
fn every_code_offers_desktops_actions_and_none_resends_after_tools() {
    let rows: &[Case] = &[
        ("auth", "auth", false, Some(A::UpdateApiKey), Some(A::Retry)),
        (
            "auth",
            "auth_permanent",
            false,
            Some(A::UpdateApiKey),
            Some(A::Retry),
        ),
        (
            "billing",
            "billing",
            false,
            Some(A::OpenBilling),
            Some(A::SwitchProvider),
        ),
        ("provider", "rate_limit", true, Some(A::Retry), None),
        (
            "provider",
            "upstream_rate_limit",
            true,
            Some(A::Retry),
            None,
        ),
        ("provider", "overloaded", true, Some(A::Retry), None),
        ("provider", "server_error", true, Some(A::Retry), None),
        ("provider", "timeout", true, Some(A::Retry), None),
        (
            "endpoint",
            "timeout",
            true,
            Some(A::Retry),
            Some(A::OpenSetupGuideLocal),
        ),
        ("streaming", "stream_drop", true, Some(A::Retry), None),
        (
            "provider",
            "ssl_cert_verification",
            false,
            Some(A::OpenSetupGuideTls),
            None,
        ),
        (
            "endpoint",
            "ssl_cert_verification",
            false,
            Some(A::OpenSetupGuideLocal),
            None,
        ),
        (
            "provider",
            "upstream_blocked",
            false,
            Some(A::SwitchProvider),
            None,
        ),
        (
            "provider",
            "context_overflow",
            false,
            Some(A::Compress),
            Some(A::StartNewSession),
        ),
        (
            "provider",
            "payload_too_large",
            false,
            Some(A::Compress),
            Some(A::StartNewSession),
        ),
        (
            "provider",
            "model_not_found",
            false,
            Some(A::ChooseModel),
            None,
        ),
        (
            "provider",
            "provider_policy_blocked",
            false,
            Some(A::OpenProviderSettings),
            Some(A::ChooseModel),
        ),
        (
            "provider",
            "data_policy_denied",
            false,
            Some(A::ChooseModel),
            Some(A::StartNewSession),
        ),
        (
            "provider",
            "content_policy_blocked",
            false,
            Some(A::EditMessage),
            None,
        ),
        (
            "provider",
            "format_error",
            false,
            Some(A::SwitchProvider),
            Some(A::StartNewSession),
        ),
        ("provider", "truncated", false, Some(A::Continue), None),
        ("provider", "invalid_response", true, Some(A::Retry), None),
        ("provider", "empty_response", true, Some(A::Retry), None),
        (
            "gateway",
            "loop_error",
            true,
            Some(A::Retry),
            Some(A::StartNewSession),
        ),
        (
            "gateway",
            "SESSION_NOT_OWNED",
            false,
            Some(A::StartNewSession),
            None,
        ),
        ("gateway", "SESSION_OWNER_BUSY", true, Some(A::Retry), None),
        (
            "gateway",
            "cron_session_read_only",
            false,
            Some(A::StartNewSession),
            None,
        ),
        (
            "gateway",
            "session_read_only",
            false,
            Some(A::StartNewSession),
            None,
        ),
        (
            "gateway",
            "workspace_unavailable",
            true,
            Some(A::Retry),
            Some(A::StartNewSession),
        ),
        (
            "gateway",
            "launch_credentials_unavailable",
            false,
            Some(A::StartNewSession),
            None,
        ),
        (
            "endpoint",
            "local_runtime_unavailable",
            true,
            Some(A::Retry),
            Some(A::SwitchProvider),
        ),
        (
            "endpoint",
            "local_runtime_unavailable",
            false,
            Some(A::SwitchProvider),
            None,
        ),
        ("gateway", "SESSION_OWNER_UNCONFIRMED", false, None, None),
        (
            "gateway",
            "agent_init_failed",
            true,
            Some(A::Retry),
            Some(A::OpenModelSettings),
        ),
        (
            "disk",
            "disk_full",
            false,
            Some(A::OpenHermesFolder),
            Some(A::Retry),
        ),
        ("gateway", "no_reply", true, Some(A::Retry), None),
        (
            "provider",
            "free_tier_disabled",
            false,
            Some(A::SignInFreeTier),
            None,
        ),
        (
            "provider",
            "free_tier_rate_limited",
            true,
            Some(A::SignInFreeTier),
            Some(A::ConnectProvider),
        ),
        (
            "provider",
            "free_tier_at_capacity",
            true,
            Some(A::SignInFreeTier),
            Some(A::Retry),
        ),
        (
            "provider",
            "free_tier_model_not_free",
            false,
            Some(A::SignInFreeTier),
            None,
        ),
        (
            "provider",
            "free_tier_route",
            false,
            Some(A::SignInFreeTier),
            None,
        ),
        ("provider", "free_tier_outage", true, Some(A::Retry), None),
        (
            "provider",
            "free_tier_refused",
            false,
            Some(A::SignInFreeTier),
            None,
        ),
        (
            "billing",
            "usage_window",
            false,
            Some(A::OpenBilling),
            Some(A::ChooseModel),
        ),
        // Unknown codes fall back to the layer.
        (
            "provider",
            "brand_new",
            false,
            Some(A::SwitchProvider),
            None,
        ),
        ("gateway", "brand_new", false, None, None),
        ("runtime", "brand_new", true, Some(A::Retry), None),
    ];
    for code in ERROR_CODES {
        assert!(rows.iter().any(|r| r.1 == *code), "no row for {code}");
    }
    for &(layer, code, retryable, primary, secondary) in rows {
        let mut s = surface(layer, code, retryable);
        assert_eq!(pair(&s), (primary, secondary), "{layer}/{code}");
        s.tools_may_have_run = true;
        let (p, q) = pair(&s);
        for a in [p, q].into_iter().flatten() {
            assert!(
                !matches!(a, A::Retry | A::RetryAtReset),
                "{layer}/{code} resends"
            );
        }
        let kept = [primary, secondary]
            .into_iter()
            .flatten()
            .find(|a| *a != A::Retry);
        assert_eq!(p, kept, "{layer}/{code} keeps its other action");
    }
}

#[test]
fn credentials_pick_sign_in_or_key() {
    let oauth = ErrorSurface::parse(
        &json!({"layer": "auth", "code": "auth", "provider": "nous"}),
        "",
    )
    .unwrap();
    assert_eq!(pair(&oauth), (Some(A::SignInAgain), Some(A::Retry)));
    assert_eq!(oauth.provider_name(), "Nous Portal");

    let from_text = ErrorSurface::parse(
        &json!({"layer": "auth", "code": "auth"}),
        "No Codex credentials found",
    )
    .unwrap();
    assert_eq!(from_text.provider, "openai-codex");
    assert_eq!(from_text.auth_kind, Some(AuthKind::OAuth));

    let explicit = ErrorSurface::parse(
        &json!({"layer": "auth", "code": "auth", "provider": "nous", "auth_kind": "api_key"}),
        "",
    )
    .unwrap();
    assert_eq!(pair(&explicit).0, Some(A::UpdateApiKey));

    let blocked = ErrorSurface::parse(
        &json!({
            "layer": "auth",
            "code": "claude_code_refresh_blocked",
            "auth_kind": "oauth",
            "provider": "anthropic",
            "provider_label": "Anthropic",
            "message": "Renew your external CLI login on this device, then retry.",
            "retryable": false
        }),
        "",
    )
    .unwrap();
    assert_eq!(blocked.code, "claude_code_refresh_blocked");
    assert_eq!(pair(&blocked), (Some(A::Retry), Some(A::SignInAgain)));
}

#[test]
fn limits_follow_the_reset_and_the_plan() {
    let at = |code: &str, secs: i64| {
        ErrorSurface::parse(
            &json!({"layer": "provider", "code": code, "resets_at": NOW / 1000 + secs}),
            "",
        )
        .unwrap()
    };
    assert_eq!(
        pair(&at("rate_limit", 60)),
        (Some(A::RetryAtReset), Some(A::Retry))
    );
    assert_eq!(pair(&at("rate_limit", -60)), (Some(A::Retry), None));
    assert_eq!(
        pair(&at("rate_limit", 40 * 86_400)),
        (Some(A::Retry), None),
        "too far to time"
    );

    let window = |limit: Value, secs: i64| {
        ErrorSurface::parse(
            &json!({"layer": "billing", "code": "usage_window", "retryable": false,
                "resets_at": NOW / 1000 + secs, "usage_limit": limit}),
            "",
        )
        .unwrap()
    };
    let suggest = json!({"suggestions": [{"model": "m/a", "note": "free"}, {"label": "no model"}],
        "credits": {"action": "use_credits"}});
    let s = window(suggest, 60);
    assert_eq!(pair(&s), (Some(A::SwitchToModel), Some(A::UseCredits)));
    let limit = s.usage_limit.unwrap();
    assert_eq!(limit.suggestions.len(), 1);
    assert_eq!(
        (
            limit.suggestions[0].label.as_str(),
            limit.suggestions[0].provider.as_str()
        ),
        ("m/a", "nous")
    );
    let add = json!({"credits": {"action": "add_credits"}});
    assert_eq!(
        pair(&window(add.clone(), 60)),
        (Some(A::OpenBilling), Some(A::RetryAtReset))
    );
    assert_eq!(
        pair(&window(add.clone(), -60)),
        (Some(A::OpenBilling), Some(A::Retry))
    );
    assert_eq!(
        pair(&window(add, 40 * 86_400)),
        (Some(A::OpenBilling), None)
    );
}

#[test]
fn severity_policy_and_route() {
    for (code, retryable, degraded) in [
        ("overloaded", true, true),
        ("truncated", false, true),
        ("free_tier_model_not_free", false, true),
        ("agent_init_failed", true, false),
        ("billing", false, false),
    ] {
        assert_eq!(
            surface("provider", code, retryable).is_degraded(NOW),
            degraded,
            "{code}"
        );
    }
    let mut policy = surface("provider", "provider_policy_blocked", false);
    policy.provider = "acme".into();
    assert_eq!(pair(&policy), (Some(A::ChooseModel), None));
    let mut free = surface("provider", "data_policy_denied", false);
    free.free_model = true;
    assert_eq!(
        pair(&free),
        (Some(A::UpgradePlan), Some(A::StartNewSession))
    );

    let mut s = surface("provider", "server_error", true);
    s.model = "m1".into();
    assert!(!s.route_left("m1", "openrouter"));
    assert!(s.route_left("m2", "openrouter"));
    assert!(s.route_left("m1", "nous"));
    assert!(!s.route_left("m1", "custom"));
    assert!(!surface("gateway", "loop_error", true).route_left("m2", "nous"));
}

#[test]
fn garbled_descriptors_are_ignored_and_refusals_are_recovered() {
    assert_eq!(ErrorSurface::parse(&json!(null), ""), None);
    assert_eq!(
        ErrorSurface::parse(&json!({"layer": "<script>", "code": "auth"}), ""),
        None
    );
    let s = ErrorSurface::parse(
        &json!({"layer": "gateway", "resets_at": "soon", "usage_limit": 7, "tools_may_have_run": "yes"}),
        "",
    )
    .unwrap();
    assert_eq!((s.code.as_str(), s.retryable), ("unknown", true));
    assert!(s.resets_at.is_none() && s.usage_limit.is_none() && !s.tools_may_have_run);
    // Only the free-plan card links out, so no other code carries a remote link.
    let billing =
        json!({"layer": "billing", "code": "billing", "billing_url": "https://x.example"});
    assert_eq!(ErrorSurface::parse(&billing, "").unwrap().billing_url, None);

    let code = |v: Value, text: &str| ErrorSurface::recover(&v, text).map(|s| s.code);
    assert_eq!(
        code(Value::Null, "OSError: [Errno 28] No space left on device"),
        Some("disk_full".into())
    );
    assert_eq!(
        code(Value::Null, "Session already has a live owner"),
        Some("SESSION_NOT_OWNED".into())
    );
    assert_eq!(code(Value::Null, "boom"), None);
    assert!(!is_disk_full_message("fencing_enospcx"));
    assert!(ErrorSurface::from_submit_reason("SESSION_OWNER_BUSY").is_some_and(|s| s.retryable));
    assert_eq!(ErrorSurface::from_submit_reason("other"), None);
}
