//! Pure evaluation of conditional provider subscription usage heading chips,
//! persistent usage policies, multi-account pools, account limits, and dated
//! `last_known` readings (`6ecdb1f` `provider-limit.ts`, `provider-status-chip.tsx`,
//! `provider-usage-heading.tsx`).

use wings_i18n::generated::strings;
use wings_protocol::core::CatalogProvider;
use wings_protocol::core::ProviderUsageWindow;
use wings_protocol::core::model_label::{display_model_name, picker_provider_display_name};
use wings_protocol::core::picker_usage::{
    LastKnownReason, PoolAccountState, ProviderUsage, parse_usage_iso_ms,
};
use wings_protocol::core::status::allowance::{
    StaleReason, format_resets_in, relative_time_en, stale_allowance_note,
};

use crate::model::model_picker_usage::{PoolAccountBar, ProviderUsageChip, UsageChipTone};

/// Remaining percentage at or below which a conditional live/stale chip renders.
pub const USAGE_NOTICE_PERCENT: u8 = 20;
/// Remaining percentage at or below which a conditional live chip uses warning tone.
pub const USAGE_WARN_PERCENT: u8 = 10;

#[derive(Clone, Debug)]
struct LiveWindow {
    label: String,
    remaining: u8,
    reset_ms: Option<u64>,
}

fn non_empty<'a>(s: &'a str, fb: &'a str) -> &'a str {
    let t = s.trim();
    if t.is_empty() { fb } else { t }
}

fn live_windows(raw: &[ProviderUsageWindow], now_ms: u64) -> Vec<LiveWindow> {
    let mut out: Vec<LiveWindow> = raw
        .iter()
        .filter(|w| w.used_percent.is_finite())
        .filter_map(|w| {
            let reset_ms = w.resets_at.as_deref().and_then(parse_usage_iso_ms);
            if reset_ms.is_some_and(|ms| ms <= now_ms) {
                return None;
            }
            let remaining = (100.0 - w.used_percent).round().clamp(0.0, 100.0) as u8;
            Some(LiveWindow {
                label: w.label.clone(),
                remaining,
                reset_ms,
            })
        })
        .collect();
    out.sort_by_key(|w| w.remaining);
    out
}

/// Formats a future reset timestamp relative to `now_ms` as `"in <dur>"`.
pub fn format_reset_phrase(reset_ms: Option<u64>, now_ms: u64) -> Option<String> {
    format_resets_in(reset_ms, now_ms).map(|dur| format!("in {dur}"))
}

fn fmt_window_line(w: &LiveWindow, now_ms: u64) -> String {
    match format_reset_phrase(w.reset_ms, now_ms) {
        Some(r) => format!("{}: {}% left, resets {r}", w.label, w.remaining),
        None => format!("{}: {}% left", w.label, w.remaining),
    }
}

fn fmt_pct(value: f64, precision: u8) -> String {
    if precision == 0 {
        format!("{value:.0}")
    } else {
        format!("{value:.1}")
    }
}

fn account_reset_ms(provider: &CatalogProvider, now_ms: u64) -> Option<Option<u64>> {
    if !provider
        .limit_scope
        .as_deref()
        .is_some_and(|s| s.eq_ignore_ascii_case("account"))
    {
        return None;
    }
    let reset = provider
        .limit_resets_at
        .as_deref()
        .and_then(parse_usage_iso_ms);
    if reset.is_some_and(|ms| ms <= now_ms) {
        return None;
    }
    Some(reset)
}

fn persistent_chip(usage: &ProviderUsage, pname: &str, now_ms: u64) -> Option<ProviderUsageChip> {
    let precision = if usage.precision == Some(0) { 0 } else { 1 };
    let (mut warn, mut danger) = (
        usage
            .warn_used_percent
            .filter(|x| x.is_finite())
            .unwrap_or(80.0),
        usage
            .danger_used_percent
            .filter(|x| x.is_finite())
            .unwrap_or(95.0),
    );
    if danger < warn {
        (warn, danger) = (80.0, 95.0);
    }
    let show_unavailable = usage.show_unavailable != Some(false);
    let win0 = usage.windows.first();
    if !usage.unavailable && win0.is_none() {
        return None;
    }
    let expired = win0
        .and_then(|w| w.resets_at.as_deref())
        .and_then(parse_usage_iso_ms)
        .is_some_and(|ms| ms <= now_ms);
    let used_ok = win0.map(|w| w.used_percent).filter(|x| x.is_finite());
    if expired && !usage.unavailable {
        // The period is over: the number is old, but no read failed.
        return None;
    }
    if usage.unavailable || used_ok.is_none() {
        return show_unavailable.then(|| ProviderUsageChip {
            label: strings::SHELL_MODEL_MENU_USAGE_UNAVAILABLE.to_owned(),
            remaining_pct: 0,
            tone: UsageChipTone::Muted,
            persistent: true,
            tooltip_lines: vec![],
            pool_accounts: vec![],
        });
    }
    let spent = used_ok.unwrap_or(0.0).clamp(0.0, 100.0);
    let rem = 100.0 - spent;
    let tone = if spent >= danger {
        UsageChipTone::Danger
    } else if spent >= warn {
        UsageChipTone::Warning
    } else {
        UsageChipTone::Success
    };
    let heading = usage
        .summary_label
        .as_deref()
        .or_else(|| win0.map(|w| w.label.as_str()))
        .filter(|s| !s.is_empty())
        .unwrap_or(pname);
    let mut lines = vec![format!(
        "{heading}: {}% used · {}% remaining",
        fmt_pct(spent, precision),
        fmt_pct(rem, precision)
    )];
    for w in live_windows(&usage.windows, now_ms) {
        lines.push(fmt_window_line(&w, now_ms));
    }
    for share in &usage.model_shares {
        if share.percent.is_finite() && share.percent > 0.0 && !share.model_id.is_empty() {
            let dn = display_model_name(&share.model_id);
            let label = non_empty(&dn, &share.model_id);
            lines.push(format!("{label}: {}%", fmt_pct(share.percent, precision)));
        }
    }
    Some(ProviderUsageChip {
        label: format!("{}% remaining", fmt_pct(rem, precision)),
        remaining_pct: rem.round().clamp(0.0, 100.0) as u8,
        tone,
        persistent: true,
        tooltip_lines: lines,
        pool_accounts: vec![],
    })
}

fn pool_chip(
    provider: &CatalogProvider,
    usage: &ProviderUsage,
    now_ms: u64,
) -> Option<ProviderUsageChip> {
    if usage.accounts.is_empty() {
        return None;
    }
    let mut bars = Vec::with_capacity(usage.accounts.len());
    let mut limited = 0usize;
    let mut earliest_reset: Option<u64> = None;
    for (idx, acct) in usage.accounts.iter().enumerate() {
        let reset_ms = acct.resets_at.as_deref().and_then(parse_usage_iso_ms);
        let wins = live_windows(&acct.windows, now_ms);
        let expired = reset_ms.is_some_and(|ms| ms <= now_ms);
        let stale = acct.state == PoolAccountState::Ready && wins.is_empty();
        let eff = if expired || stale {
            PoolAccountState::Unknown
        } else {
            acct.state
        };
        let is_limited = eff == PoolAccountState::Limited;
        let is_unavail = matches!(
            eff,
            PoolAccountState::Unknown | PoolAccountState::Unavailable
        );
        if is_limited {
            limited += 1;
            if let Some(ms) = reset_ms {
                earliest_reset = Some(earliest_reset.map_or(ms, |cur| cur.min(ms)));
            }
        }
        let tightest = wins.first();
        let rem = if is_limited || is_unavail {
            0
        } else {
            tightest.map_or(0, |w| w.remaining)
        };
        let status = match eff {
            PoolAccountState::Unknown => strings::SHELL_MODEL_MENU_POOL_UNKNOWN.to_owned(),
            PoolAccountState::Unavailable => strings::SHELL_MODEL_MENU_POOL_UNAVAILABLE.to_owned(),
            PoolAccountState::Limited => match format_reset_phrase(reset_ms, now_ms) {
                Some(r) => format!("{} · resets {r}", strings::SHELL_MODEL_MENU_LIMITED),
                None => strings::SHELL_MODEL_MENU_LIMITED.to_owned(),
            },
            PoolAccountState::Ready => match tightest {
                Some(w) => format!("{}: {}% left", w.label, w.remaining),
                None => strings::SHELL_MODEL_MENU_POOL_UNKNOWN.to_owned(),
            },
        };
        bars.push(PoolAccountBar {
            id: acct.id.clone(),
            label: if acct.label.trim().is_empty() {
                format!("Account {}", idx + 1)
            } else {
                acct.label.clone()
            },
            status,
            remaining_pct: rem,
            low: !is_limited && !is_unavail && rem <= USAGE_NOTICE_PERCENT,
            limited: is_limited,
            unavailable: is_unavail,
        });
    }
    let total = bars.len();
    let all_limited = limited == total;
    let reset_override =
        account_reset_ms(provider, now_ms).or_else(|| all_limited.then_some(earliest_reset));
    let (label, tone) = if let Some(reset_ms) = reset_override {
        let lbl = match format_reset_phrase(reset_ms, now_ms) {
            Some(r) => format!("Limited · resets {r}"),
            None => strings::SHELL_MODEL_MENU_LIMITED.to_owned(),
        };
        (lbl, UsageChipTone::Warning)
    } else if limited > 0 {
        (
            format!("{limited}/{total} accounts limited"),
            UsageChipTone::Muted,
        )
    } else {
        let noun = if total == 1 { "account" } else { "accounts" };
        (format!("{total} {noun}"), UsageChipTone::Muted)
    };
    Some(ProviderUsageChip {
        label,
        remaining_pct: 0,
        tone,
        persistent: false,
        tooltip_lines: vec![],
        pool_accounts: bars,
    })
}

fn close_to_limit(pname: &str, low: bool) -> Vec<String> {
    let line = low.then(|| format!("{pname} is close to its usage limit."));
    line.into_iter().collect()
}

/// Computes the provider usage heading chip for `provider` at `now_ms`.
///
/// Precedence:
/// 1. Multi-account credential pool (per-account bars, never averaged).
/// 2. Persistent usage policy (first window + remaining bar even above threshold).
/// 3. Account-wide rate limit (`limit_scope == "account"`).
/// 4. Tightest live window (its reset shows at `<= 20%`; warning at `<= 10%`; expired dropped).
/// 5. Unexpired dated `last_known` reading (muted, never live).
pub fn compute_provider_usage_chip(
    provider: &CatalogProvider,
    now_ms: u64,
) -> Option<ProviderUsageChip> {
    let pname = non_empty(&provider.name, picker_provider_display_name(&provider.slug));
    if let Some(usage) = provider.usage.as_ref() {
        if let Some(chip) = pool_chip(provider, usage, now_ms) {
            return Some(chip);
        }
        if provider.has_persistent_usage() {
            return persistent_chip(usage, pname, now_ms);
        }
    }
    if let Some(reset_ms) = account_reset_ms(provider, now_ms) {
        let phrase = format_reset_phrase(reset_ms, now_ms);
        let label = match &phrase {
            Some(r) => format!("Limited · resets {r}"),
            None => strings::SHELL_MODEL_MENU_LIMITED.to_owned(),
        };
        let tip = match &phrase {
            Some(r) => format!(
                "{pname} hit its usage limit. Resets {r}; you can still pick a model for after."
            ),
            None => format!(
                "{pname} hit its usage limit. You can still pick a model for after it resets."
            ),
        };
        return Some(ProviderUsageChip {
            label,
            remaining_pct: 0,
            tone: UsageChipTone::Warning,
            persistent: false,
            tooltip_lines: vec![tip],
            pool_accounts: vec![],
        });
    }
    let raw_windows = provider
        .usage
        .as_ref()
        .filter(|u| !u.windows.is_empty())
        .map_or(provider.usage_windows.as_slice(), |u| u.windows.as_slice());
    let wins = live_windows(raw_windows, now_ms);
    if let Some(tightest) = wins.first() {
        let low = tightest.remaining <= USAGE_NOTICE_PERCENT;
        let reset = low.then(|| format_reset_phrase(tightest.reset_ms, now_ms));
        let label = match reset.flatten() {
            Some(r) => format!("{}% left · resets {r}", tightest.remaining),
            None => format!("{}% left", tightest.remaining),
        };
        let mut lines = close_to_limit(pname, low);
        lines.extend(wins.iter().map(|w| fmt_window_line(w, now_ms)));
        return Some(ProviderUsageChip {
            label,
            remaining_pct: tightest.remaining,
            tone: if tightest.remaining <= USAGE_WARN_PERCENT {
                UsageChipTone::Warning
            } else {
                UsageChipTone::Muted
            },
            persistent: false,
            tooltip_lines: lines,
            pool_accounts: vec![],
        });
    }
    let last = provider
        .usage
        .as_ref()
        .and_then(|u| u.last_known.as_ref())?;
    let as_of_ms = parse_usage_iso_ms(&last.as_of)?;
    let expires_at_ms = parse_usage_iso_ms(&last.expires_at)?;
    if expires_at_ms <= now_ms {
        return None;
    }
    let stale_wins = live_windows(&last.windows, now_ms);
    let tightest = stale_wins.first()?;
    let low = tightest.remaining <= USAGE_NOTICE_PERCENT;
    let ago = relative_time_en(as_of_ms, now_ms);
    let retry_ms = last.retry_at.as_deref().and_then(parse_usage_iso_ms);
    let reason = match last.reason {
        LastKnownReason::Failed => StaleReason::Failed,
        LastKnownReason::Throttled => StaleReason::Throttled,
    };
    let mut lines = close_to_limit(pname, low);
    lines.extend(stale_wins.iter().map(|w| fmt_window_line(w, now_ms)));
    lines.push(stale_allowance_note(as_of_ms, retry_ms, reason, now_ms));
    Some(ProviderUsageChip {
        label: format!("{}% left as of {ago}", tightest.remaining),
        remaining_pct: tightest.remaining,
        tone: UsageChipTone::Muted,
        persistent: false,
        tooltip_lines: lines,
        pool_accounts: vec![],
    })
}

const CONTEXT_VARIANT_SUFFIX: &str = "-900k";
const FAST_VARIANT_SUFFIX: &str = "-fast";

/// One collapsed logical model family (base id plus optional `-fast` / `-900k` siblings).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelFamily {
    pub id: String,
    pub fast_id: Option<String>,
    pub context_id: Option<String>,
}

impl ModelFamily {
    /// Returns `true` when `id` matches the base or collapsed fast/context sibling.
    pub fn contains_id(&self, id: &str) -> bool {
        self.id == id
            || self.fast_id.as_deref() == Some(id)
            || self.context_id.as_deref() == Some(id)
    }
}

fn ends_with_date_snapshot(id: &str) -> bool {
    let b = id.as_bytes();
    b.len() > 9 && b[b.len() - 9] == b'-' && b[b.len() - 8..].iter().all(u8::is_ascii_digit)
}

fn strip_ci_suffix<'a>(id: &'a str, suffix: &str) -> Option<&'a str> {
    let split = id.len().checked_sub(suffix.len())?;
    (split > 0
        && id
            .get(split..)
            .is_some_and(|t| t.eq_ignore_ascii_case(suffix)))
    .then(|| id.get(..split))
    .flatten()
}

/// Collapses `-fast`, `-900k`, and superseded `-YYYYMMDD` siblings into their base row
/// (UTF-8 boundary-safe; skips `moa` preset names).
pub fn collapse_model_families(slug: &str, models: &[String]) -> Vec<ModelFamily> {
    use std::collections::HashSet;
    if slug.trim().eq_ignore_ascii_case("moa") {
        return models
            .iter()
            .filter(|m| !m.is_empty())
            .map(|id| ModelFamily {
                id: id.clone(),
                fast_id: None,
                context_id: None,
            })
            .collect();
    }
    let present: HashSet<&str> = models.iter().map(String::as_str).collect();
    let (mut consumed, mut out) = (HashSet::<String>::new(), Vec::new());
    for model in models {
        if model.is_empty() || consumed.contains(model) {
            continue;
        }
        if strip_ci_suffix(model, FAST_VARIANT_SUFFIX).is_some_and(|b| present.contains(b))
            || strip_ci_suffix(model, CONTEXT_VARIANT_SUFFIX).is_some_and(|b| present.contains(b))
            || (ends_with_date_snapshot(model)
                && model
                    .get(..model.len() - 9)
                    .is_some_and(|b| present.contains(b)))
        {
            continue;
        }
        let fc = format!("{model}{FAST_VARIANT_SUFFIX}");
        let cc = format!("{model}{CONTEXT_VARIANT_SUFFIX}");
        let fast_id = present.contains(fc.as_str()).then_some(fc);
        let context_id = present.contains(cc.as_str()).then_some(cc);
        consumed.insert(model.clone());
        for s in fast_id.iter().chain(&context_id) {
            consumed.insert(s.clone());
        }
        out.push(ModelFamily {
            id: model.clone(),
            fast_id,
            context_id,
        });
    }
    out
}

/// Returns `p.models` merged with matching `custom` entries (skipping `moa` and dupes).
pub fn merged_provider_models(
    p: &CatalogProvider,
    custom: &[crate::model::CustomModelEntry],
) -> Vec<String> {
    let mut out = p.models.clone();
    if p.slug.trim().eq_ignore_ascii_case("moa") {
        return out;
    }
    for c in custom {
        if c.provider.trim().eq_ignore_ascii_case(p.slug.trim())
            && !c.model.is_empty()
            && !out.iter().any(|m| m == &c.model)
        {
            out.push(c.model.clone());
        }
    }
    out
}

fn rank_to_milli(v: Option<f64>) -> Option<u32> {
    let scaled = (v?.max(0.0) * 1_000.0).round();
    (scaled.is_finite() && scaled <= f64::from(u32::MAX)).then_some(scaled as u32)
}

/// Builds capability-gated [`crate::model::RowEditCaps`] for one family row.
pub fn build_row_caps(
    p: &CatalogProvider,
    fam: &ModelFamily,
    saved_effort: Option<&str>,
    saved_service_tier: Option<&str>,
) -> crate::model::RowEditCaps {
    build_row_caps_for_variant(p, fam, None, saved_effort, saved_service_tier)
}

/// The base family owns its controls, but the active route declares the effort ladder.
pub fn build_row_caps_for_variant(
    p: &CatalogProvider,
    fam: &ModelFamily,
    active_variant: Option<&str>,
    saved_effort: Option<&str>,
    saved_service_tier: Option<&str>,
) -> crate::model::RowEditCaps {
    use crate::model::{EffortLevel, RowEditCaps};
    let c = p.capabilities.get(&fam.id);
    let route = active_variant.and_then(|id| p.capabilities.get(id));
    let ladder = route.or(c);
    // Only an unlisted large-context variant inherits base Persistent support.
    let persistent_supported =
        if active_variant.is_some() && active_variant == fam.fast_id.as_deref() {
            route
        } else {
            ladder
        }
        .is_some_and(|x| x.persistent_reasoning);
    let effort_levels = ladder.map_or_else(Vec::new, |x| {
        x.reasoning_efforts
            .iter()
            .filter_map(|s| EffortLevel::from_wire(s).filter(|l| l.wire_name() == s))
            .filter(|&l| l != EffortLevel::Persistent || persistent_supported)
            .collect()
    });
    RowEditCaps {
        reasoning: c.is_none_or(|x| x.reasoning),
        can_disable_reasoning: c.is_none_or(|x| x.can_disable_reasoning),
        effort_levels_declared: ladder.is_some_and(|x| !x.reasoning_efforts.is_empty()),
        effort_levels,
        persistent_supported,
        fast_param: c.is_some_and(|x| x.fast),
        ultrafast: c.is_some_and(|x| x.ultrafast),
        daybreak: c.is_some_and(|x| x.daybreak),
        fast_variant_id: fam.fast_id.clone(),
        context_variant_id: fam.context_id.clone(),
        context_tokens: c.and_then(|x| x.context_window),
        saved_effort: saved_effort.map(str::to_owned),
        saved_service_tier: saved_service_tier.map(str::to_owned),
    }
}

/// Builds [`crate::model::ModelRowMeta`] for one family row (limits, plan block,
/// free/multiplier tags + tone, task ranks, preset chips, and active variant ID).
pub fn build_row_meta(
    p: &CatalogProvider,
    fam: &ModelFamily,
    saved_effort: Option<&str>,
    saved_service_tier: Option<&str>,
    active_variant: Option<String>,
    now_ms: u64,
) -> Option<crate::model::ModelRowMeta> {
    use crate::model::{ModelRowMeta, ModelRowTagTone};
    use wings_protocol::core::picker_usage::{
        UsageMultiplierTone, format_usage_multiplier, is_model_plan_free, plan_blocks_model,
        plan_model_multiplier, usage_multiplier_tone,
    };
    let mut meta = ModelRowMeta {
        active_variant_id: active_variant,
        ..ModelRowMeta::default()
    };
    let acct_limited = p
        .limit_scope
        .as_deref()
        .is_some_and(|s| s.eq_ignore_ascii_case("account"))
        && p.limit_resets_at
            .as_deref()
            .and_then(parse_usage_iso_ms)
            .is_some_and(|ms| ms > now_ms);
    if acct_limited || plan_blocks_model(p, &fam.id) {
        meta.dimmed = true;
    }
    if p.limit_scope
        .as_deref()
        .is_some_and(|s| s.eq_ignore_ascii_case("models"))
        && let Some(ms) = [Some(fam.id.as_str()), fam.fast_id.as_deref()]
            .into_iter()
            .flatten()
            .filter_map(|id| p.model_limits.get(id))
            .filter_map(|raw| parse_usage_iso_ms(raw))
            .filter(|&ms| ms > now_ms)
            .max()
    {
        meta.dimmed = true;
        meta.tag_tone = ModelRowTagTone::Warning;
        if let Some(phrase) = format_reset_phrase(Some(ms), now_ms) {
            meta.tag = Some(format!("resets {phrase}"));
        }
    }
    if meta.tag.is_none() {
        if is_model_plan_free(p, &fam.id) {
            meta.tag = Some(strings::SHELL_MODEL_MENU_FREE.to_owned());
            meta.tag_tone = ModelRowTagTone::Success;
        } else if let Some(mult) = plan_model_multiplier(p, &fam.id) {
            meta.tag = Some(format_usage_multiplier(mult));
            meta.tag_tone = match usage_multiplier_tone(mult) {
                UsageMultiplierTone::Low => ModelRowTagTone::Neutral,
                UsageMultiplierTone::Mid => ModelRowTagTone::Warning,
                UsageMultiplierTone::High => ModelRowTagTone::Danger,
            };
        }
    }
    let rank = p.task_ranks.get(&fam.id);
    meta.coding_rank_milli = rank_to_milli(rank.and_then(|r| r.coding));
    meta.everyday_rank_milli = rank_to_milli(rank.and_then(|r| r.everyday));
    if let Some(eff) = saved_effort {
        meta.preset_chips.push(eff.to_ascii_uppercase());
    }
    match saved_service_tier {
        Some("ultrafast") => meta.preset_chips.push("ULTRAFAST".to_owned()),
        Some("priority") => meta
            .preset_chips
            .push(strings::SHELL_MODEL_MENU_FAST.to_ascii_uppercase()),
        _ => {}
    }
    let any = meta.tag.is_some()
        || !meta.preset_chips.is_empty()
        || meta.dimmed
        || meta.active_variant_id.is_some()
        || meta.coding_rank_milli.is_some()
        || meta.everyday_rank_milli.is_some();
    any.then_some(meta)
}

/// Builds Nous/plan heading warning, limit line, basis line, and recommended IDs.
pub fn build_provider_notice(
    p: &CatalogProvider,
    visible_ids: &[&str],
    now_ms: u64,
) -> Option<crate::model::ProviderGroupNotice> {
    use crate::model::ProviderGroupNotice;
    use wings_protocol::core::picker_usage::{
        PlanLimitMode, is_usage_window_plan, plan_limit, plan_paused_warning, plan_usage_basis,
    };
    let warning = plan_paused_warning(p).map(str::to_owned);
    let (limit_line, limit_is_wait) = match plan_limit(p) {
        Some(lim) => {
            let lbl = if lim.label.trim().is_empty() {
                "Plan"
            } else {
                lim.label.trim()
            };
            let mut parts = vec![format!("{lbl} limit reached")];
            if let Some(phrase) = format_reset_phrase(lim.resets_at_ms, now_ms) {
                parts.push(format!("resets {phrase}"));
            }
            match lim.mode {
                PlanLimitMode::Wait => parts.push("only free models until then".to_owned()),
                PlanLimitMode::Credits => parts.push("using credits".to_owned()),
                PlanLimitMode::Unknown => {}
            }
            (
                Some(parts.join(" \u{00b7} ")),
                lim.mode == PlanLimitMode::Wait,
            )
        }
        None => (None, false),
    };
    let basis_line = plan_usage_basis(p, visible_ids).map(|b| format!("1\u{00d7} = {b}"));
    let recommended_ids = p
        .plan_usage
        .as_ref()
        .filter(|_| is_usage_window_plan(p))
        .map(|u| u.featured_model_ids.clone())
        .unwrap_or_default();
    let any = warning.is_some()
        || limit_line.is_some()
        || basis_line.is_some()
        || !recommended_ids.is_empty();
    any.then_some(ProviderGroupNotice {
        warning,
        limit_line,
        limit_is_wait,
        basis_line,
        recommended_ids,
    })
}

fn hash_windows(h: &mut impl std::hash::Hasher, ws: &[ProviderUsageWindow]) {
    use std::hash::Hash;
    ws.len().hash(h);
    for w in ws {
        (w.label.as_str(), w.used_percent.to_bits(), &w.resets_at).hash(h);
    }
}

/// Hashes `catalog` usage, limits, reauth, ranks, and plan metadata, returning
/// `true` when any provider contains time-sensitive reset/window readings.
pub fn hash_catalog_usage(h: &mut impl std::hash::Hasher, catalog: &[CatalogProvider]) -> bool {
    use std::hash::Hash;
    let mut has_timed = false;
    for p in catalog {
        (
            p.authenticated,
            p.is_user_defined,
            p.reauth_required,
            &p.reauth_email,
            &p.limit_scope,
            &p.limit_resets_at,
        )
            .hash(h);
        (
            p.model_limits.len(),
            &p.usage_free_models,
            p.usage_multipliers.len(),
            p.task_ranks.len(),
        )
            .hash(h);
        for kv in &p.model_limits {
            kv.hash(h);
        }
        hash_windows(h, &p.usage_windows);
        if let Some(pu) = p.plan_usage.as_ref() {
            (
                pu.kind.as_str(),
                &pu.paused_reason,
                pu.credits_pay,
                pu.credits_pay_known,
                &pu.featured_model_ids,
            )
                .hash(h);
            for g in &pu.gauges {
                (
                    g.label.as_str(),
                    g.left_fraction.to_bits(),
                    g.resets_at_ms,
                    &g.scope,
                )
                    .hash(h);
            }
            has_timed = true;
        }
        has_timed |= p.limit_scope.is_some() || !p.usage_windows.is_empty() || p.usage.is_some();
        if let Some(u) = p.usage.as_ref() {
            (
                u.on_demand,
                u.unavailable,
                u.display_mode as u8,
                u.precision,
                u.warn_used_percent.map(f64::to_bits),
                u.danger_used_percent.map(f64::to_bits),
                u.show_unavailable,
                &u.summary_label,
                u.accounts.len(),
            )
                .hash(h);
            hash_windows(h, &u.windows);
            for a in &u.accounts {
                (a.id.as_str(), a.label.as_str(), a.state as u8, &a.resets_at).hash(h);
                hash_windows(h, &a.windows);
            }
            if let Some(lk) = u.last_known.as_ref() {
                (
                    lk.as_of.as_str(),
                    lk.expires_at.as_str(),
                    lk.reason as u8,
                    &lk.retry_at,
                )
                    .hash(h);
                hash_windows(h, &lk.windows);
            }
            for s in &u.model_shares {
                (s.model_id.as_str(), s.percent.to_bits()).hash(h);
            }
        }
    }
    has_timed
}
