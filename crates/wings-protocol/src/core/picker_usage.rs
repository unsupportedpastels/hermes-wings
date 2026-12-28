//! Typed model-picker provider usage, credential pools, plan metadata, and
//! scoped `model.options { picker_usage: true }` merging.
//!
//! Aligned with `6ecdb1f`:
//! - `apps/shared/src/gateway-contract.generated.ts` (`PlanUsage`, `ProviderUsage*`)
//! - `hermes_cli/model_picker_usage.py`
//! - `apps/desktop/src/components/use-picker-usage.ts`
//! - `apps/desktop/src/lib/provider-limit.ts`

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use super::chat::{array, field};
use super::status::allowance::parse_rfc3339_ms;
use super::types::{CatalogProvider, ModelCaps, ModelPricing, ModelTaskRank, ProviderUsageWindow};
use super::{Action, Client, Phase};

const MAX_USAGE_WINDOWS: usize = 64;
const MAX_USAGE_ACCOUNTS: usize = 64;
const MAX_USAGE_SHARES: usize = 64;
const MAX_PLAN_GAUGES: usize = 32;
const MAX_PLAN_IDS: usize = 4_096;
const MAX_TEXT_BYTES: usize = 512;

#[path = "picker_usage_state.rs"]
mod state;
pub use state::{ModelOptionOutcome, ModelPickOutcome};
pub(super) use state::{ModelsScope, OptionWriteScope, PickerUsageState};

/// Display policy returned by `account_usage_policy().display_mode`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UsageDisplayMode {
    #[default]
    LowOnly,
    Persistent,
}

/// Per-entry state of a multi-account credential pool row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PoolAccountState {
    Ready,
    Limited,
    #[default]
    Unknown,
    Unavailable,
}

/// One account inside a multi-entry credential pool (`usage.accounts[]`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProviderUsageAccount {
    pub id: String,
    pub label: String,
    pub windows: Vec<ProviderUsageWindow>,
    pub state: PoolAccountState,
    pub resets_at: Option<String>,
}

/// Why the refresh after a `last_known` reading did not replace it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LastKnownReason {
    #[default]
    Failed,
    Throttled,
}

/// Dated last-good reading carried apart from live windows after a failed or
/// throttled refresh (`usage.last_known`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProviderUsageLastKnown {
    pub windows: Vec<ProviderUsageWindow>,
    pub as_of: String,
    pub expires_at: String,
    pub reason: LastKnownReason,
    pub retry_at: Option<String>,
}

/// One model's share of a provider's persistent pooled allowance.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProviderUsageShare {
    pub model_id: String,
    pub percent: f64,
}

/// Typed `model.options` `providers[].usage` payload.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProviderUsage {
    pub windows: Vec<ProviderUsageWindow>,
    pub accounts: Vec<ProviderUsageAccount>,
    pub last_known: Option<ProviderUsageLastKnown>,
    pub on_demand: bool,
    pub unavailable: bool,
    pub model_shares: Vec<ProviderUsageShare>,
    pub display_mode: UsageDisplayMode,
    pub precision: Option<u8>,
    pub warn_used_percent: Option<f64>,
    pub danger_used_percent: Option<f64>,
    pub show_unavailable: Option<bool>,
    pub summary_label: Option<String>,
}

/// One server allowance gauge inside `providers[].plan_usage.gauges`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlanUsageGauge {
    pub label: String,
    pub left_fraction: f64,
    pub style: String,
    pub resets_at_ms: Option<u64>,
    pub scope: Option<String>,
    pub title: Option<String>,
}

/// Typed `providers[].plan_usage` payload for window-plan providers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlanUsage {
    pub kind: String,
    pub plan: Option<String>,
    pub gauges: Vec<PlanUsageGauge>,
    pub subscription_model_ids: Vec<String>,
    pub featured_model_ids: Vec<String>,
    pub paused_reason: Option<String>,
    pub credits_pay: bool,
    pub credits_pay_known: Option<bool>,
}

fn bounded_str(v: &Value) -> Option<String> {
    let s = v.as_str()?.trim();
    (!s.is_empty() && s.len() <= MAX_TEXT_BYTES).then(|| s.to_owned())
}

fn finite_f64(v: &Value) -> Option<f64> {
    v.as_f64().filter(|x| x.is_finite())
}

fn parse_windows(v: &Value) -> Vec<ProviderUsageWindow> {
    array(v)
        .iter()
        .take(MAX_USAGE_WINDOWS)
        .filter_map(|win| {
            let used_percent = finite_f64(&win["used_percent"])?;
            let scope = match win["scope"].as_str() {
                Some("account") => Some("account".to_owned()),
                Some("model") => Some("model".to_owned()),
                _ => None,
            };
            Some(ProviderUsageWindow {
                label: bounded_str(&win["label"]).unwrap_or_default(),
                used_percent,
                resets_at: bounded_str(&win["resets_at"]),
                scope,
            })
        })
        .collect()
}

fn parse_accounts(v: &Value) -> Vec<ProviderUsageAccount> {
    array(v)
        .iter()
        .take(MAX_USAGE_ACCOUNTS)
        .filter_map(|entry| {
            let id = bounded_str(&entry["id"])?;
            let state = match entry["state"].as_str() {
                Some("ready") => PoolAccountState::Ready,
                Some("limited") => PoolAccountState::Limited,
                Some("unavailable") => PoolAccountState::Unavailable,
                _ => PoolAccountState::Unknown,
            };
            Some(ProviderUsageAccount {
                id,
                label: bounded_str(&entry["label"]).unwrap_or_default(),
                windows: parse_windows(&entry["windows"]),
                state,
                resets_at: bounded_str(&entry["resets_at"]),
            })
        })
        .collect()
}

fn parse_last_known(v: &Value) -> Option<ProviderUsageLastKnown> {
    if !v.is_object() {
        return None;
    }
    let as_of = bounded_str(&v["as_of"])?;
    let expires_at = bounded_str(&v["expires_at"])?;
    let windows = parse_windows(&v["windows"]);
    if windows.is_empty() {
        return None;
    }
    let reason = if v["reason"].as_str() == Some("throttled") {
        LastKnownReason::Throttled
    } else {
        LastKnownReason::Failed
    };
    Some(ProviderUsageLastKnown {
        windows,
        as_of,
        expires_at,
        reason,
        retry_at: bounded_str(&v["retry_at"]),
    })
}

fn parse_shares(v: &Value) -> Vec<ProviderUsageShare> {
    array(v)
        .iter()
        .take(MAX_USAGE_SHARES)
        .filter_map(|item| {
            let model_id = bounded_str(&item["model_id"])?;
            let percent = finite_f64(&item["percent"]).filter(|p| *p >= 0.0)?;
            Some(ProviderUsageShare { model_id, percent })
        })
        .collect()
}

/// Parses a `providers[].usage` JSON object, returning `None` when absent/non-object.
pub fn parse_provider_usage(v: &Value) -> Option<ProviderUsage> {
    if !v.is_object() {
        return None;
    }
    let display_mode = if v["display_mode"].as_str() == Some("persistent") {
        UsageDisplayMode::Persistent
    } else {
        UsageDisplayMode::LowOnly
    };
    let precision = v["precision"]
        .as_u64()
        .and_then(|n| u8::try_from(n.min(4)).ok());
    Some(ProviderUsage {
        windows: parse_windows(&v["windows"]),
        accounts: parse_accounts(&v["accounts"]),
        last_known: parse_last_known(&v["last_known"]),
        on_demand: v["on_demand"].as_bool() == Some(true),
        unavailable: v["unavailable"].as_bool() == Some(true),
        model_shares: parse_shares(&v["model_shares"]),
        display_mode,
        precision,
        warn_used_percent: finite_f64(&v["warn_used_percent"]),
        danger_used_percent: finite_f64(&v["danger_used_percent"]),
        show_unavailable: v["show_unavailable"].as_bool(),
        summary_label: bounded_str(&v["summary_label"]),
    })
}

/// Parses a `providers[].plan_usage` JSON object, returning `None` when absent/invalid.
pub fn parse_plan_usage(v: &Value) -> Option<PlanUsage> {
    if !v.is_object() {
        return None;
    }
    let kind = bounded_str(&v["kind"])?;
    let gauges = array(&v["gauges"])
        .iter()
        .take(MAX_PLAN_GAUGES)
        .filter_map(|g| {
            let left_fraction = finite_f64(&g["left_fraction"])?;
            let resets_at_ms = finite_f64(&g["resets_at_ms"])
                .filter(|ms| *ms > 0.0)
                .map(|ms| ms as u64);
            Some(PlanUsageGauge {
                label: bounded_str(&g["label"]).unwrap_or_default(),
                left_fraction,
                style: bounded_str(&g["style"]).unwrap_or_default(),
                resets_at_ms,
                scope: bounded_str(&g["scope"]),
                title: bounded_str(&g["title"]),
            })
        })
        .collect();
    let str_vec = |key: &str| -> Vec<String> {
        array(&v[key])
            .iter()
            .take(MAX_PLAN_IDS)
            .filter_map(bounded_str)
            .collect()
    };
    Some(PlanUsage {
        kind,
        plan: bounded_str(&v["plan"]),
        gauges,
        subscription_model_ids: str_vec("subscription_model_ids"),
        featured_model_ids: str_vec("featured_model_ids"),
        paused_reason: bounded_str(&v["paused_reason"]),
        credits_pay: v["credits_pay"].as_bool() == Some(true),
        credits_pay_known: v["credits_pay"].as_bool(),
    })
}

/// Populates pricing, capabilities, multipliers, limits, usage, and plan metadata on `cat`.
pub(super) fn parse_provider_extras(cat: &mut CatalogProvider, provider: &Value) {
    fn obj_iter(v: &Value) -> impl Iterator<Item = (&String, &Value)> {
        v.as_object().into_iter().flatten()
    }
    cat.authenticated = provider["authenticated"].as_bool();
    cat.is_user_defined = provider["is_user_defined"].as_bool() == Some(true);
    cat.pricing_pending = provider["pricing_pending"].as_bool() == Some(true);
    cat.usage_pending = provider["usage_pending"].as_bool() == Some(true);
    cat.usage_basis = bounded_str(&provider["usage_basis"]);
    cat.usage_basis_name = bounded_str(&provider["usage_basis_name"]);
    cat.usage_free_models = array(&provider["usage_free_models"])
        .iter()
        .take(MAX_PLAN_IDS)
        .filter_map(bounded_str)
        .collect();
    cat.reauth_required = provider["reauth_required"].as_bool() == Some(true);
    cat.reauth_email = bounded_str(&provider["reauth_email"]);
    let ranks_obj = provider
        .get("taskRanks")
        .or_else(|| provider.get("task_ranks"));
    if let Some(ranks) = ranks_obj {
        for (m, r) in obj_iter(ranks).take(MAX_PLAN_IDS) {
            let coding = finite_f64(&r["coding"]).filter(|x| *x >= 0.0);
            let everyday = finite_f64(&r["everyday"]).filter(|x| *x >= 0.0);
            if coding.is_some() || everyday.is_some() {
                cat.task_ranks
                    .insert(m.clone(), ModelTaskRank { coding, everyday });
            }
        }
    }
    for (m, p) in obj_iter(&provider["pricing"]) {
        let dp = p["discount_percent"].as_u64().filter(|&d| d > 0);
        cat.pricing.insert(
            m.clone(),
            ModelPricing {
                input: field(p, "input").into(),
                output: field(p, "output").into(),
                cache: field(p, "cache").into(),
                free: p["free"] == true,
                discount_percent: dp.map(|d| u32::try_from(d).unwrap_or(u32::MAX)),
            },
        );
    }
    for (m, c) in obj_iter(&provider["capabilities"]) {
        let re = array(&c["reasoning_efforts"])
            .iter()
            .filter_map(Value::as_str);
        cat.capabilities.insert(
            m.clone(),
            ModelCaps {
                fast: c["fast"] == true,
                ultrafast: c["ultrafast"] == true,
                daybreak: c["daybreak"] == true,
                reasoning: c["reasoning"] == true,
                can_disable_reasoning: c["can_disable_reasoning"] != false,
                persistent_reasoning: c["persistent_reasoning"] == true,
                reasoning_efforts: re.map(str::to_owned).collect(),
                context_window: c["context_window"].as_u64(),
            },
        );
    }
    for (m, val) in obj_iter(&provider["usage_multipliers"]) {
        if let Some(x) = finite_f64(val) {
            cat.usage_multipliers.insert(m.clone(), x);
        }
    }
    let lim = &provider["limit"];
    cat.limit_scope = bounded_str(&lim["scope"]);
    cat.limit_resets_at = bounded_str(&lim["resets_at"]);
    for (m, r) in obj_iter(&lim["models"]) {
        if let Some(r) = bounded_str(r) {
            cat.model_limits.insert(m.clone(), r);
        }
    }
    cat.usage = parse_provider_usage(&provider["usage"]);
    cat.usage_windows = cat
        .usage
        .as_ref()
        .map(|u| u.windows.clone())
        .unwrap_or_default();
    cat.plan_usage = parse_plan_usage(&provider["plan_usage"]);
}

/// Extracts `(lowercase_slug -> ProviderUsage)` from a `picker_usage: true` reply.
pub fn parse_picker_usage_reply(v: &Value) -> HashMap<String, ProviderUsage> {
    let mut out = HashMap::new();
    for row in array(&v["providers"]) {
        let slug = field(row, "slug").trim();
        if slug.is_empty() || slug.len() > 256 {
            continue;
        }
        if let Some(usage) = parse_provider_usage(&row["usage"]) {
            out.insert(slug.to_ascii_lowercase(), usage);
        }
    }
    out
}

/// Merges usage-only `picker_usage: true` rows into `catalog` by lowercase slug
/// without ever replacing or clearing any provider's `models`.
///
/// Matches Desktop `use-picker-usage.ts:79-88`: any signed-in, single-account
/// `on_demand` row omitted from `fetched` (or when `fetched` is `None` on RPC
/// failure) is marked `unavailable: true` and its prior windows are cleared so
/// stale readings never masquerade as live.
pub fn merge_picker_usage(
    catalog: &mut [CatalogProvider],
    fetched: Option<&HashMap<String, ProviderUsage>>,
) -> bool {
    let mut changed = false;
    for row in catalog.iter_mut() {
        if !row.is_on_demand_usage() {
            continue;
        }
        let key = row.slug.trim().to_ascii_lowercase();
        let Some(prev) = row.usage.as_ref() else {
            continue;
        };
        let next = match fetched.and_then(|map| map.get(&key)) {
            Some(incoming) => ProviderUsage {
                windows: incoming.windows.clone(),
                accounts: incoming.accounts.clone(),
                last_known: incoming.last_known.clone(),
                on_demand: true,
                unavailable: incoming.unavailable,
                model_shares: incoming.model_shares.clone(),
                display_mode: if incoming.display_mode == UsageDisplayMode::Persistent {
                    UsageDisplayMode::Persistent
                } else {
                    prev.display_mode
                },
                precision: incoming.precision.or(prev.precision),
                warn_used_percent: incoming.warn_used_percent.or(prev.warn_used_percent),
                danger_used_percent: incoming.danger_used_percent.or(prev.danger_used_percent),
                show_unavailable: incoming.show_unavailable.or(prev.show_unavailable),
                summary_label: incoming
                    .summary_label
                    .clone()
                    .or_else(|| prev.summary_label.clone()),
            },
            None => ProviderUsage {
                windows: Vec::new(),
                model_shares: Vec::new(),
                unavailable: true,
                on_demand: true,
                ..prev.clone()
            },
        };
        if row.usage.as_ref() != Some(&next) {
            row.usage_windows = next.windows.clone();
            row.usage = Some(next);
            changed = true;
        }
    }
    changed
}

/// Formats a reset timestamp in UTC (`4:30 PM` on the same UTC day or within 6h,
/// else `Oct 6, 9:00 AM`), mirroring `provider-limit.ts:157-165` deterministically.
pub fn format_reset_utc(reset_ms: u64, now_ms: u64) -> Option<String> {
    const SIX_HOURS_MS: u64 = 6 * 3_600_000;
    let secs = i64::try_from(reset_ms / 1_000).ok()?;
    let dt = time::OffsetDateTime::from_unix_timestamp(secs).ok()?;
    let now_secs = i64::try_from(now_ms / 1_000).ok()?;
    let now_dt = time::OffsetDateTime::from_unix_timestamp(now_secs).ok()?;
    let same_day = dt.date() == now_dt.date();
    let within_6h = reset_ms >= now_ms && reset_ms - now_ms < SIX_HOURS_MS;
    let hour24 = dt.hour();
    let (hour12, ampm) = match hour24 {
        0 => (12, "AM"),
        1..=11 => (hour24, "AM"),
        12 => (12, "PM"),
        _ => (hour24 - 12, "PM"),
    };
    let clock = format!("{hour12}:{:02} {ampm}", dt.minute());
    if same_day || within_6h {
        Some(clock)
    } else {
        let month = match dt.month() {
            time::Month::January => "Jan",
            time::Month::February => "Feb",
            time::Month::March => "Mar",
            time::Month::April => "Apr",
            time::Month::May => "May",
            time::Month::June => "Jun",
            time::Month::July => "Jul",
            time::Month::August => "Aug",
            time::Month::September => "Sep",
            time::Month::October => "Oct",
            time::Month::November => "Nov",
            time::Month::December => "Dec",
        };
        Some(format!("{month} {}, {clock}", dt.day()))
    }
}

/// Parses an RFC 3339 timestamp string into non-negative epoch milliseconds.
pub fn parse_usage_iso_ms(raw: &str) -> Option<u64> {
    parse_rfc3339_ms(raw)
}

const MAX_CUSTOM_SLUG_BYTES: usize = 256;
/// Returns `true` when `raw` is a valid non-empty custom model ID slug (`<= 256` bytes, no whitespace/control).
pub fn is_valid_custom_model_slug(raw: &str) -> bool {
    let s = raw.trim();
    !s.is_empty()
        && s.len() <= MAX_CUSTOM_SLUG_BYTES
        && !s.chars().any(|c| c.is_whitespace() || c.is_control())
}
/// Resolution mode when a `usage_window` plan gauge reaches 0% left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanLimitMode {
    Credits,
    Wait,
    Unknown,
}
/// Summary of an exhausted `usage_window` plan gauge (`plan-usage.ts`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanLimitInfo {
    pub label: String,
    pub resets_at_ms: Option<u64>,
    pub mode: PlanLimitMode,
}

/// Visual tone for a per-model usage multiplier tag (`plan-usage.ts`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsageMultiplierTone {
    Low,
    Mid,
    High,
}

/// Returns `true` when `provider` uses a `usage_window` plan.
pub fn is_usage_window_plan(p: &CatalogProvider) -> bool {
    p.plan_usage
        .as_ref()
        .is_some_and(|u| u.kind == "usage_window")
}

/// Returns `true` when `model` is free via `:free`, `usage_free_models`, or pricing.
pub fn is_model_plan_free(p: &CatalogProvider, model: &str) -> bool {
    model.ends_with(":free")
        || p.usage_free_models.iter().any(|m| m == model)
        || p.pricing.get(model).is_some_and(|pr| pr.free)
}

/// Returns a heading warning phrase when a `usage_window` subscription is paused.
pub fn plan_paused_warning(p: &CatalogProvider) -> Option<&'static str> {
    let reason = p.plan_usage.as_ref()?.paused_reason.as_deref()?;
    is_usage_window_plan(p).then_some(if reason == "payment_past_due" {
        "paused: renewal unpaid"
    } else {
        "paused"
    })
}

fn gauge_full(g: &&PlanUsageGauge) -> bool {
    g.left_fraction.is_finite() && g.left_fraction <= 0.0
}

fn gauge_is_all(g: &PlanUsageGauge) -> bool {
    g.scope.as_deref().unwrap_or("all") == "all"
}

/// Returns the active exhausted gauge summary for a `usage_window` provider.
pub fn plan_limit(p: &CatalogProvider) -> Option<PlanLimitInfo> {
    let plan = p
        .plan_usage
        .as_ref()
        .filter(|u| u.kind == "usage_window" && u.paused_reason.is_none())?;
    let chosen = plan
        .gauges
        .iter()
        .find(|g| gauge_full(g) && gauge_is_all(g))
        .or_else(|| plan.gauges.iter().find(gauge_full))?;
    let resets_at_ms = plan
        .gauges
        .iter()
        .filter(gauge_full)
        .filter_map(|g| g.resets_at_ms)
        .max()
        .or(chosen.resets_at_ms);
    let mode = match plan.credits_pay_known {
        Some(true) => PlanLimitMode::Credits,
        Some(false) => PlanLimitMode::Wait,
        None if plan.credits_pay => PlanLimitMode::Credits,
        None => PlanLimitMode::Unknown,
    };
    Some(PlanLimitInfo {
        label: chosen.label.clone(),
        resets_at_ms,
        mode,
    })
}

/// Returns `true` when an exhausted `all`-scope `usage_window` gauge blocks `model`.
pub fn plan_blocks_model(p: &CatalogProvider, model: &str) -> bool {
    let Some(plan) = p.plan_usage.as_ref().filter(|u| u.kind == "usage_window") else {
        return false;
    };
    !plan.credits_pay
        && !is_model_plan_free(p, model)
        && !plan.subscription_model_ids.iter().any(|m| m == model)
        && plan
            .gauges
            .iter()
            .any(|g| gauge_full(&g) && gauge_is_all(g))
}

/// Returns the positive non-1× usage multiplier for `model`, if declared.
pub fn plan_model_multiplier(p: &CatalogProvider, model: &str) -> Option<f64> {
    p.usage_multipliers
        .get(model)
        .copied()
        .filter(|&m| m.is_finite() && m > 0.0 && (m - 1.0).abs() > 1e-6)
}

/// Returns the provider's usage-basis label when any visible model displays a multiplier.
pub fn plan_usage_basis(p: &CatalogProvider, visible_ids: &[&str]) -> Option<String> {
    if !is_usage_window_plan(p)
        || !visible_ids
            .iter()
            .any(|id| !is_model_plan_free(p, id) && plan_model_multiplier(p, id).is_some())
    {
        return None;
    }
    p.usage_basis_name
        .as_deref()
        .or(p.usage_basis.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Formats a usage multiplier matching `plan-usage.ts` (`<0.1×`, `0.4×`, `2×`, `15×`).
pub fn format_usage_multiplier(mult: f64) -> String {
    if !mult.is_finite() || mult <= 0.0 {
        return String::new();
    }
    if mult < 0.1 {
        return "<0.1\u{00d7}".to_owned();
    }
    let rounded = (mult * 10.0).round() / 10.0;
    if (rounded.fract()).abs() < 1e-6 {
        format!("{rounded:.0}\u{00d7}")
    } else {
        format!("{rounded:.1}\u{00d7}")
    }
}

/// Classifies a usage multiplier into semantic tone (`Low` `< 15`, `Mid` `15..50`, `High` `>= 50`).
pub fn usage_multiplier_tone(mult: f64) -> UsageMultiplierTone {
    if mult >= 50.0 {
        UsageMultiplierTone::High
    } else if mult >= 15.0 {
        UsageMultiplierTone::Mid
    } else {
        UsageMultiplierTone::Low
    }
}

impl Client {
    /// Monotonic counter incremented when catalog or `picker_usage` rows change.
    pub fn picker_usage_revision(&self) -> u64 {
        self.picker_usage.revision
    }

    /// Returns `true` when at least one single-account catalog row asks for
    /// on-demand usage (`usage.on_demand == true`).
    pub fn has_on_demand_picker_usage(&self) -> bool {
        self.model_catalog
            .iter()
            .any(CatalogProvider::is_on_demand_usage)
    }

    /// Returns `true` while a `model.options { picker_usage: true }` read is pending.
    pub fn picker_usage_loading(&self) -> bool {
        self.pending
            .values()
            .any(|p| matches!(p.action, Action::PickerUsage(_)))
    }

    /// Marks the model picker open and issues a separate `picker_usage: true`
    /// read when online and at least one on-demand provider row exists.
    pub fn load_picker_usage(&mut self) -> bool {
        self.picker_usage.is_open = true;
        if self.phase != Phase::Online
            || self.picker_usage_loading()
            || !self.has_on_demand_picker_usage()
        {
            return false;
        }
        self.picker_usage.open_gen = self.picker_usage.open_gen.wrapping_add(1);
        let open_gen = self.picker_usage.open_gen;
        let mut params = json!({"explicit_only": true, "picker_usage": true});
        if self.routed_on_slot() && !self.chat.id.is_empty() {
            params["session_id"] = json!(self.chat.id);
        }
        self.rpc_sent(Action::PickerUsage(open_gen), "model.options", params)
    }

    /// Closes the model picker scope and retires any pending `picker_usage` read
    /// so late replies are never merged after close.
    pub fn close_picker_usage(&mut self) {
        self.picker_usage.is_open = false;
        self.picker_usage.invalidate_open();
        self.pending
            .retain(|_, p| !matches!(p.action, Action::PickerUsage(_)));
    }

    /// Merges a `picker_usage: true` payload into the active catalog without
    /// wiping `models` (used by receipts and deterministic tests).
    pub fn apply_picker_usage(&mut self, v: &Value) -> bool {
        if !self.in_scope(v) {
            return false;
        }
        let fetched = parse_picker_usage_reply(v);
        let changed = merge_picker_usage(&mut self.model_catalog, Some(&fetched));
        if changed {
            self.picker_usage.bump_revision();
        }
        changed
    }

    pub(super) fn apply_picker_usage_for(&mut self, open_gen: u64, v: &Value) {
        if !self.picker_usage.is_open || open_gen != self.picker_usage.open_gen {
            return;
        }
        let _ = self.apply_picker_usage(v);
    }

    pub(super) fn fail_picker_usage_for(&mut self, open_gen: u64) {
        if !self.picker_usage.is_open || open_gen != self.picker_usage.open_gen {
            return;
        }
        if merge_picker_usage(&mut self.model_catalog, None) {
            self.picker_usage.bump_revision();
        }
    }

    pub(super) fn record_current_models_scope(&mut self, rpc_id: u64, session_id: String) {
        let pending_ids: HashSet<u64> = self.pending.keys().copied().collect();
        self.picker_usage
            .retain_pending_slot(self.slot, &pending_ids);
        let (view_id, binding) = self
            .tabs
            .get(self.routing.unwrap_or(self.selected))
            .filter(|t| t.slot == self.slot)
            .map_or((None, 0), |t| (Some(t.view_id), t.binding));
        let scope = ModelsScope {
            view_id,
            binding,
            session_id,
            profile: self.profile().to_owned(),
        };
        self.picker_usage
            .record_models_scope(self.slot, rpc_id, scope);
    }

    /// Records the settled outcome of a `session.mutate { operation: "model" }`
    /// RPC for the currently routed tab when `binding` still matches.
    pub fn record_model_pick_outcome(
        &mut self,
        rpc_id: u64,
        binding: u64,
        model: &super::Model,
        accepted: bool,
    ) {
        let Some(tab) = self.tabs.get(self.routing.unwrap_or(self.selected)) else {
            return;
        };
        if tab.binding != binding {
            return;
        }
        self.picker_usage
            .record_model_pick_outcome(ModelPickOutcome {
                rpc_id,
                view_id: tab.view_id,
                binding,
                provider: model.provider.clone(),
                model: model.model.clone(),
                accepted,
            });
    }

    /// Drains settled `Action::Model` outcomes recorded since the last poll.
    pub fn take_model_pick_outcomes(&mut self) -> Vec<ModelPickOutcome> {
        std::mem::take(&mut self.picker_usage.model_pick_outcomes)
    }
}

#[cfg(test)]
#[path = "picker_usage_tests.rs"]
mod tests;
