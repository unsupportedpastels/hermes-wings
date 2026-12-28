//! Focused route subscription allowance (Desktop `lib/route-allowance.ts`,
//! `lib/usage-percent.ts`, `lib/time.ts`, and `context-usage-panel.tsx`).
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StaleReason {
    Failed,
    Throttled,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AllowanceWindow {
    pub id: String,
    pub title: Option<String>,
    pub used_fraction: f64,
    pub resets_at_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RouteAllowanceState {
    Live {
        windows: Vec<AllowanceWindow>,
    },
    Stale {
        windows: Vec<AllowanceWindow>,
        as_of_ms: u64,
        expires_at_ms: u64,
        retry_at_ms: Option<u64>,
        reason: StaleReason,
    },
    Unavailable,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RouteAllowance {
    pub provider: String,
    pub state: RouteAllowanceState,
}

fn finite(v: &Value) -> Option<f64> {
    v.as_f64().filter(|x| x.is_finite())
}

/// Parses an RFC 3339 timestamp string into non-negative epoch milliseconds.
pub fn parse_rfc3339_ms(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let dt = time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339).ok()?;
    let ms = dt.unix_timestamp_nanos() / 1_000_000;
    u64::try_from(ms).ok()
}

fn parse_iso_ms(v: &Value) -> Option<u64> {
    parse_rfc3339_ms(v.as_str()?)
}

fn plan_windows(row: &Value) -> Vec<AllowanceWindow> {
    row["plan_usage"]["gauges"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|g| {
            let left = finite(&g["left_fraction"])?;
            let id = g["label"].as_str().unwrap_or_default().to_owned();
            let title = g["title"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let resets_at_ms = finite(&g["resets_at_ms"])
                .filter(|ms| *ms > 0.)
                .map(|ms| ms as u64);
            Some(AllowanceWindow {
                id,
                title,
                used_fraction: (1. - left).clamp(0., 1.),
                resets_at_ms,
            })
        })
        .collect()
}

fn provider_windows(v: &Value) -> Vec<AllowanceWindow> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|w| {
            let used_pct = finite(&w["used_percent"])?;
            let id = w["label"].as_str().unwrap_or_default().to_owned();
            Some(AllowanceWindow {
                id,
                title: None,
                used_fraction: (used_pct / 100.).clamp(0., 1.),
                resets_at_ms: parse_iso_ms(&w["resets_at"]),
            })
        })
        .collect()
}

/// Mirrors Desktop `routeAllowance(options, nowMs)` in `lib/route-allowance.ts:40-46, 120-171`.
/// When `options.provider` is absent/empty, selects the unique provider marked `is_current: true`.
pub fn parse_route_allowance(options: &Value, now_ms: u64) -> Option<RouteAllowance> {
    let providers = options["providers"].as_array()?;
    let slug = options["provider"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);

    let matches: Vec<&Value> = providers
        .iter()
        .filter(|row| match &slug {
            Some(s) => row["slug"]
                .as_str()
                .is_some_and(|r| r.eq_ignore_ascii_case(s)),
            None => row["is_current"].as_bool() == Some(true),
        })
        .collect();
    if matches.len() != 1 {
        return None;
    }
    let row = matches[0];
    if row["is_user_defined"].as_bool() == Some(true) {
        return None;
    }
    if row["usage"]["accounts"]
        .as_array()
        .is_some_and(|a| !a.is_empty())
    {
        return None;
    }

    let provider = row["name"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| row["slug"].as_str())
        .unwrap_or_default()
        .to_owned();

    let is_current = |w: &AllowanceWindow| w.resets_at_ms.is_none_or(|r| r > now_ms);

    if row["plan_usage"]["kind"].as_str() == Some("usage_window") {
        let windows: Vec<_> = plan_windows(row).into_iter().filter(is_current).collect();
        return (!windows.is_empty()).then_some(RouteAllowance {
            provider,
            state: RouteAllowanceState::Live { windows },
        });
    }

    let usage = row.get("usage").filter(|u| u.is_object())?;
    if usage["unavailable"].as_bool() == Some(true) {
        return Some(RouteAllowance {
            provider,
            state: RouteAllowanceState::Unavailable,
        });
    }

    let windows: Vec<_> = provider_windows(&usage["windows"])
        .into_iter()
        .filter(is_current)
        .collect();
    if !windows.is_empty() {
        return Some(RouteAllowance {
            provider,
            state: RouteAllowanceState::Live { windows },
        });
    }

    let last = usage.get("last_known").filter(|l| l.is_object())?;
    let last_windows: Vec<_> = provider_windows(&last["windows"])
        .into_iter()
        .filter(is_current)
        .collect();
    let as_of_ms = parse_iso_ms(&last["as_of"])?;
    let expires_at_ms = parse_iso_ms(&last["expires_at"])?;
    if last_windows.is_empty() || expires_at_ms <= now_ms {
        return None;
    }
    let reason = if last["reason"].as_str() == Some("throttled") {
        StaleReason::Throttled
    } else {
        StaleReason::Failed
    };
    Some(RouteAllowance {
        provider,
        state: RouteAllowanceState::Stale {
            windows: last_windows,
            as_of_ms,
            expires_at_ms,
            retry_at_ms: parse_iso_ms(&last["retry_at"]),
            reason,
        },
    })
}

/// Mirrors `@hermes/shared` `gaugeTitle` with `t.modelPicker` English labels.
pub fn gauge_title<'a>(id: &'a str, title: Option<&'a str>) -> &'a str {
    match id {
        "day" => "Today",
        "week" => "Week",
        "month" => "Month",
        "top_tier" => "Large models (monthly)",
        _ => title.filter(|t| !t.is_empty()).unwrap_or(id),
    }
}

/// Mirrors Desktop `formatPercentUsed` (`lib/usage-percent.ts:6-19`).
pub fn format_percent_used(used: f64) -> String {
    let clamped = used.clamp(0., 1.);
    let bp = ((clamped * 10_000. * 1e6).round() / 1e6).floor() as u64;
    if bp == 0 {
        "0%".into()
    } else if bp < 100 {
        "<1%".into()
    } else {
        format!("{}%", bp / 100)
    }
}

/// Mirrors Desktop `formatResetsIn` (`lib/usage-percent.ts:23-44`).
pub fn format_resets_in(resets_at_ms: Option<u64>, now_ms: u64) -> Option<String> {
    let resets = resets_at_ms?;
    let seconds = resets.saturating_sub(now_ms) / 1000;
    if seconds < 60 {
        return None;
    }
    let days = seconds / 86_400;
    let hours = (seconds % 86_400) / 3_600;
    if days > 0 {
        return Some(if hours > 0 {
            format!("{days}d {hours}h")
        } else {
            format!("{days}d")
        });
    }
    let minutes = (seconds % 3_600) / 60;
    Some(if hours > 0 {
        format!("{hours}h")
    } else {
        format!("{minutes}m")
    })
}

/// Mirrors Desktop `relativeTime` (`lib/time.ts:115-134`) in English (`numeric: 'auto', style: 'short'`).
pub fn relative_time_en(target_ms: u64, now_ms: u64) -> String {
    const SECOND: f64 = 1_000.;
    const MINUTE: f64 = 60_000.;
    const HOUR: f64 = 3_600_000.;
    const DAY: f64 = 86_400_000.;
    let diff = target_ms as f64 - now_ms as f64;
    let abs = diff.abs();
    let past = diff < 0.;
    let fmt = |n: u64, unit: &str| {
        if n == 0 && unit == "sec." {
            return "now".to_owned();
        }
        if past {
            format!("{n} {unit} ago")
        } else {
            format!("in {n} {unit}")
        }
    };
    if abs < MINUTE {
        fmt((abs / SECOND).round() as u64, "sec.")
    } else if abs < HOUR {
        fmt((abs / MINUTE).round() as u64, "min.")
    } else if abs < DAY {
        fmt((abs / HOUR).round() as u64, "hr.")
    } else {
        let d = (abs / DAY).round() as u64;
        if d == 1 {
            if past {
                "yesterday".into()
            } else {
                "tomorrow".into()
            }
        } else {
            fmt(d, "days")
        }
    }
}

/// Mirrors Desktop `staleAllowanceNote` (`lib/route-allowance.ts:96-106`, `i18n/en.ts:4585-4589`).
pub fn stale_allowance_note(
    as_of_ms: u64,
    retry_at_ms: Option<u64>,
    reason: StaleReason,
    now_ms: u64,
) -> String {
    let ago = relative_time_en(as_of_ms, now_ms);
    let retry = relative_time_en(retry_at_ms.unwrap_or(now_ms).max(now_ms), now_ms);
    let why = match reason {
        StaleReason::Throttled => format!("Usage reads are rate limited (next try {retry})"),
        StaleReason::Failed => format!("Usage could not be refreshed (next try {retry})"),
    };
    format!("Last read {ago}, not live. {why}")
}

/// Resolves the lowercase provider slug targeted by a `model.options` reply
/// (`options.provider`, or the unique `is_current: true` row).
pub(super) fn route_provider_slug(options: &Value) -> Option<String> {
    if let Some(s) = options["provider"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(s.to_ascii_lowercase());
    }
    let providers = options["providers"].as_array()?;
    let mut matches = providers.iter().filter_map(|row| {
        (row["is_current"].as_bool() == Some(true))
            .then(|| row["slug"].as_str().map(str::trim))
            .flatten()
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase)
    });
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

/// Drops expired windows and expired stale readings from `a` at `now_ms`.
pub(super) fn filter_allowance(a: &RouteAllowance, now_ms: u64) -> Option<RouteAllowance> {
    use RouteAllowanceState as S;
    if let S::Stale { expires_at_ms, .. } = a.state
        && expires_at_ms <= now_ms
    {
        return None;
    }
    let mut out = a.clone();
    let ws = match &mut out.state {
        S::Unavailable => return Some(out),
        S::Live { windows } | S::Stale { windows, .. } => windows,
    };
    ws.retain(|w| w.resets_at_ms.is_none_or(|r| r > now_ms));
    (!ws.is_empty()).then_some(out)
}
