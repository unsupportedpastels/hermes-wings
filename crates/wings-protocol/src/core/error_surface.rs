//! Structured turn-error descriptor and the recovery actions each failure offers
//! (Desktop `lib/error-surface.ts`).
//!
//! The descriptor is advisory: a gateway that sends none still gets a card with generic
//! wording and Retry. Raw provider output never feeds the title or the body.

use serde_json::Value;

use super::chat::field;

/// Browsers cannot time a longer delay, so Desktop offers no scheduled retry past it.
const MAX_TIMER_DELAY_MS: i64 = i32::MAX as i64;

pub const SETUP_GUIDE_TLS_URL: &str =
    "https://hermes-agent.nousresearch.com/docs/user-guide/security#tls-certificate-trust";
pub const SETUP_GUIDE_LOCAL_URL: &str = "https://hermes-agent.nousresearch.com/docs/user-guide/local-models#using-your-own-llama-server";

const LAYERS: &[&str] = &[
    "provider",
    "endpoint",
    "streaming",
    "auth",
    "billing",
    "gateway",
    "runtime",
    "disk",
];

/// Codes with their own title and body; any other code reads its layer's copy.
pub const ERROR_CODES: &[&str] = &[
    "auth",
    "auth_permanent",
    "billing",
    "rate_limit",
    "upstream_rate_limit",
    "overloaded",
    "server_error",
    "timeout",
    "stream_drop",
    "ssl_cert_verification",
    "upstream_blocked",
    "context_overflow",
    "payload_too_large",
    "model_not_found",
    "provider_policy_blocked",
    "data_policy_denied",
    "content_policy_blocked",
    "format_error",
    "truncated",
    "invalid_response",
    "empty_response",
    "loop_error",
    "SESSION_NOT_OWNED",
    "SESSION_OWNER_BUSY",
    "cron_session_read_only",
    "session_read_only",
    "workspace_unavailable",
    "launch_credentials_unavailable",
    "local_runtime_unavailable",
    "SESSION_OWNER_UNCONFIRMED",
    "agent_init_failed",
    "disk_full",
    "no_reply",
    "free_tier_disabled",
    "free_tier_rate_limited",
    "free_tier_at_capacity",
    "free_tier_model_not_free",
    "free_tier_route",
    "free_tier_outage",
    "free_tier_refused",
    "usage_window",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AuthKind {
    ApiKey,
    OAuth,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CreditsOption {
    UseCredits,
    AddCredits,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ModelSuggestion {
    pub model: String,
    pub label: String,
    pub note: String,
    pub provider: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct UsageLimit {
    pub suggestions: Vec<ModelSuggestion>,
    pub credits: Option<CreditsOption>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ErrorSurface {
    pub layer: String,
    pub code: String,
    pub retryable: bool,
    pub provider: String,
    pub model: String,
    pub auth_kind: Option<AuthKind>,
    pub provider_label: String,
    pub api_key_env: Option<String>,
    /// The gateway's own sentence, for free-tier, usage-window and pre-turn refusals.
    pub message: String,
    /// Epoch seconds when the limit lifts.
    pub resets_at: Option<u64>,
    pub org_id: Option<String>,
    pub billing_url: Option<String>,
    pub free_model: bool,
    pub usage_limit: Option<UsageLimit>,
    /// A tool of the failed turn may already have run, so nothing may resend it unasked.
    pub tools_may_have_run: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ErrorAction {
    Retry,
    RetryAtReset,
    UpdateApiKey,
    SignInAgain,
    SignInFreeTier,
    ConnectProvider,
    SwitchProvider,
    ChooseModel,
    Compress,
    StartNewSession,
    EditMessage,
    OpenHermesFolder,
    Continue,
    OpenProviderSettings,
    OpenSetupGuideTls,
    OpenSetupGuideLocal,
    OpenModelSettings,
    SwitchToModel,
    UseCredits,
    OpenBilling,
    UpgradePlan,
}

/// One main action and at most one more.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ErrorActions {
    pub primary: Option<ErrorAction>,
    pub secondary: Option<ErrorAction>,
}

/// Which copy entry the card reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorCopyKey<'a> {
    Code(&'a str),
    Layer(&'a str),
}

const fn one(primary: ErrorAction) -> ErrorActions {
    ErrorActions {
        primary: Some(primary),
        secondary: None,
    }
}

const fn two(primary: ErrorAction, secondary: ErrorAction) -> ErrorActions {
    ErrorActions {
        primary: Some(primary),
        secondary: Some(secondary),
    }
}

fn text(v: &Value, key: &str) -> Option<String> {
    v[key]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Epoch seconds from an integer or fractional wire value.
fn epoch(v: &Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_f64().filter(|n| n.is_finite()).map(|n| n as u64))
        .filter(|&n| n > 0)
}

fn usage_limit(v: &Value) -> Option<UsageLimit> {
    let suggestions: Vec<_> = v["suggestions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| {
            let model = text(s, "model")?;
            Some(ModelSuggestion {
                label: text(s, "label").unwrap_or_else(|| model.clone()),
                note: text(s, "note").unwrap_or_default(),
                provider: text(s, "provider").unwrap_or_else(|| "nous".into()),
                model,
            })
        })
        .collect();
    let credits = match field(&v["credits"], "action") {
        "use_credits" => Some(CreditsOption::UseCredits),
        "add_credits" | "add_credits_and_keep_going" => Some(CreditsOption::AddCredits),
        _ => None,
    };
    (!suggestions.is_empty() || credits.is_some()).then_some(UsageLimit {
        suggestions,
        credits,
    })
}

/// Name of a provider that signs in with an account, for a descriptor that carries no label.
fn oauth_provider_label(slug: &str) -> &str {
    match slug {
        "minimax-oauth" => "MiniMax",
        "nous" => "Nous Portal",
        "openai-codex" => "Codex Subscription",
        "xai-oauth" => "xAI Grok",
        _ => slug,
    }
}

fn oauth_provider_from_text(error: &str) -> Option<&'static str> {
    let lower = error.to_ascii_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|n| lower.contains(n));
    if has(&[
        "not logged into nous portal",
        "no access token found for nous portal",
        "no refresh token found for nous portal",
    ]) {
        Some("nous")
    } else if has(&["no codex credentials", "hermes auth add openai-codex"]) {
        Some("openai-codex")
    } else if has(&["no xai oauth credentials", "not logged into xai oauth"]) {
        Some("xai-oauth")
    } else if has(&[
        "not logged into minimax oauth",
        "no minimax oauth credentials",
    ]) {
        Some("minimax-oauth")
    } else {
        None
    }
}

/// True when `message` says a disk is full (Desktop `isDiskFullErrorMessage`).
pub fn is_disk_full_message(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    let word = |needle: &str| {
        lower
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .any(|w| w == needle)
    };
    [
        "no space left on device",
        "not enough space",
        "database or disk is full",
        "disk quota exceeded",
        "disk full",
        "full disk",
    ]
    .iter()
    .any(|n| lower.contains(n))
        || ["enospc", "sqlite_full", "edquot"].iter().any(|n| word(n))
}

impl ErrorSurface {
    fn refusal(layer: &str, code: &str, retryable: bool) -> Self {
        Self {
            layer: layer.into(),
            code: code.into(),
            retryable,
            ..Self::default()
        }
    }

    /// Validates a wire descriptor; `None` when it is absent or names no known layer.
    pub fn parse(v: &Value, error: &str) -> Option<Self> {
        let layer = field(v, "layer");
        if !LAYERS.contains(&layer) {
            return None;
        }
        let code = text(v, "code").unwrap_or_else(|| "unknown".into());
        let free_plan = code == "free_plan_limit";
        let mut surface = Self {
            layer: layer.to_owned(),
            retryable: v["retryable"] != false,
            provider: text(v, "provider").unwrap_or_default(),
            model: text(v, "model").unwrap_or_default(),
            auth_kind: match field(v, "auth_kind") {
                "oauth" => Some(AuthKind::OAuth),
                "api_key" => Some(AuthKind::ApiKey),
                _ => None,
            },
            provider_label: text(v, "provider_label").unwrap_or_default(),
            api_key_env: text(v, "api_key_env"),
            message: text(v, "message").unwrap_or_default(),
            resets_at: epoch(&v["resets_at"]),
            org_id: text(v, "org_id").filter(|_| free_plan),
            billing_url: text(v, "billing_url").filter(|_| free_plan),
            free_model: v["free_model"] == true,
            usage_limit: usage_limit(&v["usage_limit"]),
            tools_may_have_run: v["tools_may_have_run"] == true,
            code,
        };
        surface.resolve_auth(error);
        Some(surface)
    }

    /// The descriptor of an `error` event: the gateway's own, else the two codes its text can mean.
    pub fn recover(v: &Value, error: &str) -> Option<Self> {
        Self::parse(v, error).or_else(|| {
            if error
                .to_ascii_lowercase()
                .contains("already has a live owner")
            {
                Some(Self::refusal("gateway", "SESSION_NOT_OWNED", false))
            } else if is_disk_full_message(error) {
                Some(Self::refusal("disk", "disk_full", false))
            } else {
                None
            }
        })
    }

    /// The descriptor of a refused `prompt.submit`, from the JSON-RPC error's `reason`.
    pub fn from_submit_reason(reason: &str) -> Option<Self> {
        match reason {
            "SESSION_OWNER_UNCONFIRMED" | "SESSION_NOT_OWNED" | "session_read_only" => {
                Some(Self::refusal("gateway", reason, false))
            }
            "SESSION_OWNER_BUSY" => Some(Self::refusal("gateway", reason, true)),
            _ => None,
        }
    }

    /// Older gateways omit how the provider signs in; OAuth-only providers must reach sign-in.
    fn resolve_auth(&mut self, error: &str) {
        if self.layer != "auth" || self.auth_kind.is_some() {
            return;
        }
        let provider = self.provider.trim().to_ascii_lowercase();
        let slug = match provider.as_str() {
            "" => oauth_provider_from_text(error),
            "minimax-oauth" => Some("minimax-oauth"),
            "nous" => Some("nous"),
            "openai-codex" => Some("openai-codex"),
            "xai-oauth" => Some("xai-oauth"),
            _ => None,
        };
        if let Some(slug) = slug {
            self.auth_kind = Some(AuthKind::OAuth);
            self.provider = slug.into();
            if self.provider_label.is_empty() {
                self.provider_label = oauth_provider_label(slug).into();
            }
        }
    }

    pub fn is_free_tier(&self) -> bool {
        self.code.starts_with("free_tier_")
    }

    pub fn is_free_plan_limit(&self) -> bool {
        self.code == "free_plan_limit"
    }

    /// Label or id of the failing provider; empty when the gateway named none.
    pub fn provider_name(&self) -> &str {
        if self.provider_label.is_empty() {
            &self.provider
        } else {
            &self.provider_label
        }
    }

    /// Model without its vendor prefix.
    pub fn model_name(&self) -> &str {
        self.model.rsplit('/').next().unwrap_or_default()
    }

    pub fn copy_key(&self) -> ErrorCopyKey<'_> {
        // A server the user runs gets the "can't reach your model server" copy.
        if self.layer == "endpoint"
            && matches!(self.code.as_str(), "timeout" | "ssl_cert_verification")
        {
            return ErrorCopyKey::Layer("endpoint");
        }
        if ERROR_CODES.contains(&self.code.as_str()) {
            ErrorCopyKey::Code(&self.code)
        } else {
            ErrorCopyKey::Layer(&self.layer)
        }
    }

    /// The provider's own privacy settings page, when Hermes knows one.
    pub fn provider_settings_url(&self) -> Option<&'static str> {
        match self.provider.to_ascii_lowercase().as_str() {
            "openrouter" => Some("https://openrouter.ai/settings/privacy"),
            "nous" => Some("https://portal.nousresearch.com"),
            _ => None,
        }
    }

    /// Milliseconds until the reset, or `None` when it passed or is too far to time.
    pub fn retry_delay_ms(&self, now_ms: i64) -> Option<i64> {
        let at = i64::try_from(self.resets_at?).ok()?.checked_mul(1000)?;
        let delay = at.checked_sub(now_ms)?;
        (delay > 0 && delay <= MAX_TIMER_DELAY_MS).then_some(delay)
    }

    fn provider_side(&self) -> bool {
        matches!(
            self.layer.as_str(),
            "auth" | "billing" | "endpoint" | "provider"
        )
    }

    /// True when the chat has since left the model or provider this failure is about.
    pub fn route_left(&self, model: &str, provider: &str) -> bool {
        if !self.provider_side() {
            return false;
        }
        let differs = |failed: &str, current: &str| {
            !failed.is_empty() && !current.is_empty() && failed != current
        };
        // `custom` is the class every named endpoint shares, not a provider to compare.
        let provider_key = |p: &str| {
            let p = p.trim().to_ascii_lowercase();
            if p == "custom" { String::new() } else { p }
        };
        differs(self.model.trim(), model.trim())
            || differs(&provider_key(&self.provider), &provider_key(provider))
    }

    fn usage_window_actions(&self, now_ms: i64) -> ErrorActions {
        use ErrorAction as A;
        let Some(limit) = &self.usage_limit else {
            return two(A::OpenBilling, A::ChooseModel);
        };
        let credits = if limit.credits == Some(CreditsOption::UseCredits) {
            A::UseCredits
        } else {
            A::OpenBilling
        };
        if !limit.suggestions.is_empty() {
            return two(A::SwitchToModel, credits);
        }
        match self.resets_at {
            Some(at) if (at as i64).saturating_mul(1000) <= now_ms => two(credits, A::Retry),
            Some(_) if self.retry_delay_ms(now_ms).is_some() => two(credits, A::RetryAtReset),
            _ => one(credits),
        }
    }

    fn raw_actions(&self, now_ms: i64) -> ErrorActions {
        use ErrorAction as A;
        if self.layer == "auth" {
            let oauth = self.auth_kind == Some(AuthKind::OAuth) && !self.provider.is_empty();
            if !oauth {
                return two(A::UpdateApiKey, A::Retry);
            }
            return if self.code == "claude_code_refresh_blocked" {
                two(A::Retry, A::SignInAgain)
            } else {
                two(A::SignInAgain, A::Retry)
            };
        }
        if self.code == "local_runtime_unavailable" {
            return if self.retryable {
                two(A::Retry, A::SwitchProvider)
            } else {
                one(A::SwitchProvider)
            };
        }
        if self.copy_key() == ErrorCopyKey::Layer("endpoint") {
            return if self.code == "timeout" {
                two(A::Retry, A::OpenSetupGuideLocal)
            } else {
                one(A::OpenSetupGuideLocal)
            };
        }
        match self.code.as_str() {
            "usage_window" => return self.usage_window_actions(now_ms),
            "provider_policy_blocked" if self.provider_settings_url().is_none() => {
                return one(A::ChooseModel);
            }
            "data_policy_denied" if self.free_model => {
                return two(A::UpgradePlan, A::StartNewSession);
            }
            "billing" => return two(A::OpenBilling, A::SwitchProvider),
            "content_policy_blocked" => return one(A::EditMessage),
            "context_overflow" | "payload_too_large" => {
                return two(A::Compress, A::StartNewSession);
            }
            "data_policy_denied" => return two(A::ChooseModel, A::StartNewSession),
            "disk_full" => return two(A::OpenHermesFolder, A::Retry),
            "free_tier_at_capacity" => return two(A::SignInFreeTier, A::Retry),
            "free_tier_rate_limited" => return two(A::SignInFreeTier, A::ConnectProvider),
            "format_error" => return two(A::SwitchProvider, A::StartNewSession),
            "free_tier_outage" | "SESSION_OWNER_BUSY" => return one(A::Retry),
            "model_not_found" => return one(A::ChooseModel),
            "provider_policy_blocked" => return two(A::OpenProviderSettings, A::ChooseModel),
            "SESSION_NOT_OWNED"
            | "cron_session_read_only"
            | "session_read_only"
            | "launch_credentials_unavailable" => return one(A::StartNewSession),
            "ssl_cert_verification" => return one(A::OpenSetupGuideTls),
            "truncated" => return one(A::Continue),
            "upstream_blocked" => return one(A::SwitchProvider),
            "agent_init_failed" => return two(A::Retry, A::OpenModelSettings),
            // It may already be queued: sending again could run it twice.
            "SESSION_OWNER_UNCONFIRMED" => return ErrorActions::default(),
            "workspace_unavailable" | "loop_error" => return two(A::Retry, A::StartNewSession),
            _ => {}
        }
        if self.is_free_tier() {
            return if self.retryable {
                two(A::SignInFreeTier, A::Retry)
            } else {
                one(A::SignInFreeTier)
            };
        }
        if matches!(self.code.as_str(), "rate_limit" | "upstream_rate_limit")
            && self.retry_delay_ms(now_ms).is_some()
        {
            return two(A::RetryAtReset, A::Retry);
        }
        if self.retryable {
            return one(A::Retry);
        }
        ErrorActions {
            primary: self.provider_side().then_some(A::SwitchProvider),
            secondary: None,
        }
    }

    /// The card's actions. Nothing that resends the prompt survives when tools may have run.
    pub fn actions(&self, now_ms: i64) -> ErrorActions {
        self.actions_with_rerun(now_ms, true)
    }

    /// Like [`Self::actions`], also stripping retry actions when `can_rerun` is false
    /// (e.g. a failed turn started by a delivered background result with no user prompt).
    pub fn actions_with_rerun(&self, now_ms: i64, can_rerun: bool) -> ErrorActions {
        let actions = self.raw_actions(now_ms);
        if can_rerun && !self.tools_may_have_run {
            return actions;
        }
        let mut kept = [actions.primary, actions.secondary]
            .into_iter()
            .flatten()
            .filter(|a| !matches!(a, ErrorAction::Retry | ErrorAction::RetryAtReset));
        ErrorActions {
            primary: kept.next(),
            secondary: kept.next(),
        }
    }

    /// True when the user can keep chatting without acting on the card.
    pub fn is_degraded(&self, now_ms: i64) -> bool {
        match self.code.as_str() {
            "free_tier_model_not_free" => true,
            "agent_init_failed" => false,
            _ => matches!(
                self.actions(now_ms).primary,
                Some(ErrorAction::Retry | ErrorAction::RetryAtReset | ErrorAction::Continue)
            ),
        }
    }
}

#[cfg(test)]
#[path = "error_surface_tests.rs"]
mod tests;
