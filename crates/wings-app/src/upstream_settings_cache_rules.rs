//! Query canonicalization, eligibility predicates, and route prefetch targets
//! for [`super::SettingsCache`].

use super::super::percent_decode_utf8;

pub(super) type TargetList = &'static [(&'static str, &'static str)];

const DELEGATION_TARGETS: TargetList = &[
    ("/api/config/schema", ""),
    ("/api/config", ""),
    ("/api/delegation/routing", ""),
    ("/api/model/options", "explicit_only=1"),
];
const MOA_TARGETS: TargetList = &[
    ("/api/config/schema", ""),
    ("/api/config", ""),
    ("/api/model/options", "explicit_only=1"),
    (
        "/api/model/options",
        "explicit_only=1&include_unconfigured=1",
    ),
];
const MODEL_TARGETS: TargetList = &[
    ("/api/config/schema", ""),
    ("/api/config", ""),
    ("/api/model/options", "explicit_only=1"),
];
const CONFIG_TARGETS: TargetList = &[("/api/config/schema", ""), ("/api/config", "")];
const PROVIDERS_TARGETS: TargetList = &[(
    "/api/model/options",
    "explicit_only=1&include_unconfigured=1",
)];

pub(super) fn normalize_opt(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

pub(super) fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

pub(super) fn canonical_query(query: Option<&str>) -> (Option<String>, String) {
    let Some(raw) = query.map(str::trim).filter(|q| !q.is_empty()) else {
        return (None, String::new());
    };
    let mut profile = None;
    let mut pairs = Vec::new();
    for seg in raw.split('&').filter(|s| !s.is_empty()) {
        let (k, v) = seg.split_once('=').unwrap_or((seg, ""));
        if k.eq_ignore_ascii_case("profile") {
            let decoded = percent_decode_utf8(v).unwrap_or_else(|| v.to_owned());
            let trimmed = decoded.trim();
            if !trimmed.is_empty() {
                profile = Some(trimmed.to_owned());
            }
            continue;
        }
        pairs.push((k, v));
    }
    pairs.sort_unstable();
    let mut out = String::new();
    for (i, (k, v)) in pairs.into_iter().enumerate() {
        if i > 0 {
            out.push('&');
        }
        out.push_str(k);
        if !v.is_empty() {
            out.push('=');
            out.push_str(v);
        }
    }
    (profile, out)
}

pub(super) fn is_truthy_param(query: &str, key: &str) -> bool {
    query.split('&').filter(|s| !s.is_empty()).any(|seg| {
        let (k, v) = seg.split_once('=').unwrap_or((seg, ""));
        k.eq_ignore_ascii_case(key) && (v == "1" || v.eq_ignore_ascii_case("true"))
    })
}

pub(super) fn is_falsey_param(query: &str, key: &str) -> bool {
    query.split('&').filter(|s| !s.is_empty()).any(|seg| {
        let (k, v) = seg.split_once('=').unwrap_or((seg, ""));
        k.eq_ignore_ascii_case(key) && (v == "0" || v.eq_ignore_ascii_case("false"))
    })
}

pub(super) fn strip_param(query: &str, key: &str) -> String {
    let mut out = String::new();
    for seg in query.split('&').filter(|s| !s.is_empty()) {
        let k = seg.split_once('=').map_or(seg, |(k, _)| k);
        if k.eq_ignore_ascii_case(key) {
            continue;
        }
        if !out.is_empty() {
            out.push('&');
        }
        out.push_str(seg);
    }
    out
}

pub(super) fn is_swr_eligible(path: &str, sorted_query: &str) -> bool {
    match path {
        "/api/config/schema" => !is_truthy_param(sorted_query, "refresh"),
        "/api/model/options" => {
            !is_truthy_param(sorted_query, "refresh")
                && !is_truthy_param(sorted_query, "picker_usage")
        }
        _ => false,
    }
}

pub(super) fn is_preview_eligible(path: &str, sorted_query: &str) -> bool {
    match path {
        "/api/delegation/routing" => sorted_query.is_empty(),
        "/api/config" => !is_falsey_param(sorted_query, "include_defaults"),
        _ => false,
    }
}

pub(super) fn is_singleflight_eligible(path: &str, sorted_query: &str) -> bool {
    is_swr_eligible(path, sorted_query)
        || matches!(
            path,
            "/api/config" | "/api/delegation/routing" | "/api/config/defaults" | "/api/profiles"
        )
}

pub(super) fn is_read_only_write(method: &str, path: &str) -> bool {
    method == "POST"
        && (matches!(
            path,
            "/api/webapp/experiments/evaluate"
                | "/api/webapp/socket-ticket"
                | "/api/auth/ws-ticket"
                | "/api/sessions/owner-backfill"
                | "/api/metrics"
        ) || path.starts_with("/api/metrics/")
            || path.starts_with("/api/sessions/")
            || path.starts_with("/api/profiles/sessions/"))
}

pub(super) fn has_no_store(headers: &[(String, String)]) -> bool {
    headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("cache-control")
            && v.split(',')
                .any(|part| part.trim().eq_ignore_ascii_case("no-store"))
    })
}

pub(super) fn has_bypass_header(headers: &[(String, String)]) -> bool {
    headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("if-none-match")
            || k.eq_ignore_ascii_case("if-modified-since")
            || k.eq_ignore_ascii_case("range")
            || (k.eq_ignore_ascii_case("cache-control")
                && v.split(',').any(|part| {
                    let t = part.trim();
                    t.eq_ignore_ascii_case("no-cache") || t.eq_ignore_ascii_case("no-store")
                }))
    })
}

pub(super) fn prefetch_targets(route: &str) -> (Option<String>, TargetList) {
    let trimmed = route.trim().trim_start_matches('#');
    let no_hash = trimmed.split('#').next().unwrap_or("");
    let (base, query) = match no_hash.split_once('?') {
        Some((b, q)) => (b, q),
        None => (no_hash, ""),
    };
    if base != "/settings" || query.is_empty() {
        return (None, &[]);
    }
    let (mut tab, mut page, mut agent_profile) = (None, None, None);
    for seg in query.split('&').filter(|s| !s.is_empty()) {
        let (k, v) = seg.split_once('=').unwrap_or((seg, ""));
        let val = percent_decode_utf8(v).unwrap_or_else(|| v.to_owned());
        let val = val.trim().to_owned();
        if val.is_empty() {
            continue;
        }
        if k == "tab" {
            tab = Some(val);
        } else if k == "page" {
            page = Some(val);
        } else if k == "agentProfile" {
            agent_profile = Some(val);
        }
    }
    let targets = match (tab.as_deref(), page.as_deref()) {
        (Some("config:model"), Some("delegation")) => DELEGATION_TARGETS,
        (Some("config:model"), Some("moa")) => MOA_TARGETS,
        (Some("config:model"), _) => MODEL_TARGETS,
        (Some(t), _) if t.starts_with("config:") => CONFIG_TARGETS,
        (Some("providers"), _) => PROVIDERS_TARGETS,
        _ if agent_profile.is_some() => CONFIG_TARGETS,
        _ => &[],
    };
    (agent_profile, targets)
}
