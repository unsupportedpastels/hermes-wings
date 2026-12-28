//! Pure, zero-I/O, zero-UI multi-machine fleet agent roster aggregation.
//!
//! Mirrors `519585b:apps/desktop/electron/connection-registry.ts` (`labelSlug`,
//! `agentHandle`, `buildAgentRoster`, `pickCanonicalConnection`),
//! `roster-source-status.ts`, and `apps/desktop/src/global.d.ts`
//! (`DesktopAgentRoster` / `DesktopRosterAgent`).
//!
//! Every input and output type is strictly credential-free: tokens, headers,
//! passwords, and gateway URLs are never accepted or emitted, and embedded
//! credentials or auth secrets in labels or error strings are stripped.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::ops::Not;
use url::Url;

/// Canonical connection id for the local runtime.
pub const LOCAL_CONNECTION_ID: &str = "local";
/// Default display label for the local runtime when no label is supplied.
pub const LOCAL_CONNECTION_LABEL: &str = "This device";
/// Default profile name used when an input profile is blank.
pub const DEFAULT_PROFILE: &str = "default";
/// Upstream status token for deferred (undialed/sleeping) roster sources.
pub const CONNECT_ON_DEMAND: &str = "connect-on-demand";
/// Fallback device slug when a label has no ASCII alphanumeric characters.
pub const LABEL_SLUG_FALLBACK: &str = "connection";
/// Maximum length of a generated device slug (`connection-registry.ts:229`).
pub const LABEL_SLUG_MAX_LEN: usize = 48;

const MAX_ERROR_CHARS: usize = 800;
const MAX_ROSTER_SOURCES: usize = 256;
const MAX_PROFILES_PER_SOURCE: usize = 256;
const MAX_ROSTER_AGENTS: usize = 4096;
/// Public Hermes Cloud host suffixes (`28e866ada7:apps/shared/src/hermes-cloud.ts:8`).
pub const HERMES_CLOUD_HOST_SUFFIXES: &[&str] = &[
    ".agents.nousresearch.com",
    ".agents.staging-nousresearch.com",
];
/// Tooltip copy shown on Hermes Cloud machine headers (`28e866ada7`).
pub const CLOUD_MACHINE_TOOLTIP: &str = "Hermes Cloud Machine";
const TOKEN_LEAD: &[char] = &['(', '[', '{', '<', '"', '\''];
const TOKEN_TRAIL: &[char] = &[')', ']', '}', '>', '"', '\'', ',', ';', '.'];
const SENSITIVE_KEYS: &str = "token,access_token,access-token,refresh_token,refresh-token,\
    session_token,session-token,id_token,id-token,api_key,api-key,apikey,x-api-key,\
    x-auth-token,x-access-token,x-hermes-session-token,cf-access-client-secret,\
    cf-access-jwt-assertion,password,passwd,secret,client_secret,client-secret,\
    authorization,proxy-authorization,cookie,set-cookie,ticket,ws_ticket,ws-ticket,\
    x-hermes-gateway-ticket";

/// Strictly credential-free description of one registered connection source.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct RosterSourceInput {
    pub connection_id: String,
    pub connection_kind: String,
    pub connection_label: String,
    pub install_id: Option<String>,
    pub reachable: bool,
    pub deferred: bool,
    pub needs_sign_in: bool,
    pub error: Option<String>,
    pub profiles: Vec<RosterProfileInput>,
}

/// Strictly credential-free profile entry reported by a single source.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct RosterProfileInput {
    pub profile: String,
    pub target_profile: Option<String>,
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Not::not")]
    pub display_name_from_machine: bool,
    pub title: Option<String>,
    pub has_avatar: bool,
    pub color: Option<String>,
    pub shape: Option<String>,
    pub image_kind: Option<String>,
}

impl RosterProfileInput {
    /// Creates a minimal profile input carrying only the profile name.
    pub fn from_profile(profile: impl Into<String>) -> Self {
        Self {
            profile: profile.into(),
            ..Self::default()
        }
    }
}

/// One deduplicated, handle-assigned agent row in the union fleet roster.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FleetAgentEntry {
    pub connection_id: String,
    pub connection_kind: String,
    pub connection_label: String,
    pub profile: String,
    pub target_profile: String,
    /// Bare profile name when unique, or `<profile>-<label-slug>` (with `-2`,
    /// `-3`, ... suffix on collision). Never prefixed with `@`.
    pub handle: String,
    pub reachable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Not::not")]
    pub display_name_from_machine: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Not::not")]
    pub has_avatar: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shape: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_kind: Option<String>,
}

impl FleetAgentEntry {
    /// Returns the explicit `display_name`, suppressing machine-synthesized names
    /// on remote connections so the viewer's own connection label wins
    /// (`6ecdb1f5:apps/desktop/src/plugins/hermes-bots/labels.ts:63-68`).
    pub fn explicit_display_name(&self) -> Option<&str> {
        if self.display_name_from_machine && !self.connection_kind.eq_ignore_ascii_case("local") {
            return None;
        }
        self.display_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// Serializes this entry to the `519585b` `DesktopRosterAgent` JSON shape.
    pub fn to_desktop_json(&self) -> Value {
        let mut row = json!({
            "connectionId": self.connection_id,
            "connectionKind": self.connection_kind,
            "connectionLabel": self.connection_label,
            "profile": self.profile,
            "targetProfile": self.target_profile,
            "handle": self.handle,
            "reachable": self.reachable,
        });
        let mut meta = Map::new();
        if !self.display_name_from_machine {
            put_opt(&mut meta, "display_name", &self.display_name);
        }
        put_opt(&mut meta, "title", &self.title);
        if self.has_avatar {
            meta.insert("has_avatar".into(), json!(true));
        }
        let mut bot = Map::new();
        put_opt(&mut bot, "color", &self.color);
        put_opt(&mut bot, "shape", &self.shape);
        put_opt(&mut bot, "imageKind", &self.image_kind);
        if !bot.is_empty() {
            meta.insert("ui_meta".into(), json!({ "hermes-bots": bot }));
        }
        if !meta.is_empty() {
            row["profileMetadata"] = Value::Object(meta);
        }
        row
    }
}

/// Status summary for one source in the union fleet roster.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FleetRosterSource {
    pub connection_id: String,
    pub label: String,
    pub kind: String,
    pub reachable: bool,
    /// True when `connect-on-demand` (omitted from JSON; encoded in `error`).
    #[serde(skip)]
    pub deferred: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Not::not")]
    pub needs_sign_in: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_id: Option<String>,
}

impl FleetRosterSource {
    /// True when this source's normalized connection kind is `"cloud"`.
    pub fn is_cloud(&self) -> bool {
        self.kind.trim().eq_ignore_ascii_case("cloud")
    }

    /// True when sidebar search may query this source: skips offline, signed-out,
    /// deferred, and `connect-on-demand` sources (`28e866ada7:use-simplified-session-search.ts`).
    pub fn is_searchable(&self) -> bool {
        self.reachable
            && !self.needs_sign_in
            && !self.deferred
            && self.error.as_deref().map(str::trim) != Some(CONNECT_ON_DEMAND)
    }

    /// Serializes this source to the `519585b` `DesktopAgentRoster["sources"][number]` JSON shape.
    pub fn to_desktop_json(&self) -> Value {
        let mut src = Map::new();
        src.insert("connectionId".into(), json!(self.connection_id));
        src.insert("label".into(), json!(self.label));
        src.insert("kind".into(), json!(self.kind));
        src.insert("reachable".into(), json!(self.reachable));
        put_opt(&mut src, "error", &self.error);
        if self.needs_sign_in {
            src.insert("needsSignIn".into(), json!(true));
        }
        put_opt(&mut src, "installId", &self.install_id);
        Value::Object(src)
    }
}

/// Union agent roster across all registered connection sources.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct FleetRoster {
    pub agents: Vec<FleetAgentEntry>,
    pub sources: Vec<FleetRosterSource>,
    pub partial: bool,
}

impl FleetRoster {
    /// Returns `(agents_json, sources_json)` matching `buildAgentRoster` and
    /// `build_roster_snapshot_for` in `519585b` `DesktopAgentRoster` shape.
    pub fn to_desktop_json(&self) -> (Value, Value) {
        let a = self.agents.iter().map(FleetAgentEntry::to_desktop_json);
        let s = self.sources.iter().map(FleetRosterSource::to_desktop_json);
        (Value::Array(a.collect()), Value::Array(s.collect()))
    }
}

/// True when `url` targets a hosted Hermes Cloud agent host
/// (`28e866ada7:apps/shared/src/hermes-cloud.ts:13-25`).
pub fn is_hermes_cloud_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.contains('\\') || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let Ok(parsed) = Url::parse(trimmed) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https" | "ws" | "wss") {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    !host.starts_with('.')
        && !host.contains("..")
        && HERMES_CLOUD_HOST_SUFFIXES
            .iter()
            .any(|s| host.len() > s.len() && host.ends_with(s))
}

/// True when a saved connection row represents a Hermes Cloud machine
/// (`28e866ada7:apps/desktop/src/store/machine-versions.ts:51-55`).
pub fn is_cloud_machine_row(
    kind: &str,
    url: Option<&str>,
    cloud_account_id: Option<&str>,
    cloud_machine_id: Option<&str>,
) -> bool {
    kind.trim().eq_ignore_ascii_case("cloud")
        || (trim_non_empty(cloud_account_id).is_some()
            && trim_non_empty(cloud_machine_id).is_some())
        || url.is_some_and(is_hermes_cloud_url)
}

/// Kebab-slug of a connection label (`connection-registry.ts:223-232`).
pub fn label_slug(label: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = true;
    for ch in label.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    slug.truncate(LABEL_SLUG_MAX_LEN);
    if slug.is_empty() {
        LABEL_SLUG_FALLBACK.into()
    } else {
        slug
    }
}

/// Bare profile name or `<profile>-<label-slug>` when duplicated
/// (`connection-registry.ts:239-243`). Never includes a leading `@`.
pub fn agent_handle(profile: &str, connection_label: &str, duplicated: bool) -> String {
    let name = trim_non_empty(Some(profile)).unwrap_or_else(|| DEFAULT_PROFILE.to_owned());
    if duplicated {
        format!("{name}-{}", label_slug(connection_label))
    } else {
        name
    }
}

struct NormalizedSource {
    orig_index: usize,
    meta: FleetRosterSource,
}
struct Candidate<'a> {
    ordered_index: usize,
    orig_index: usize,
    profile: String,
    input: &'a RosterProfileInput,
}
#[derive(Eq, Hash, PartialEq)]
enum BackendKey {
    Install(String, String),
    Connection(String, String),
}

/// Builds the deduplicated, deterministically ordered union roster across `sources`.
///
/// Orders `primary_connection_id` source(s) first and remaining sources in input
/// order; deduplicates `(connection_id, profile)` first; collapses
/// `(install_id, profile)` when `install_id` is non-blank (preferring primary,
/// then `local < ssh < remote < cloud`, then earliest input); assigns
/// `agent_handle` with `-2`, `-3`, ... suffixes on remaining collisions; and
/// sets `partial = true` when any non-deferred source is unreachable or errored.
pub fn build_fleet_roster(
    sources: &[RosterSourceInput],
    primary_connection_id: &str,
) -> FleetRoster {
    let primary = trim_non_empty(Some(primary_connection_id));
    let cap = sources.len().min(MAX_ROSTER_SOURCES);
    let (mut ordered, mut rest) = (Vec::with_capacity(cap), Vec::new());
    for (orig_index, input) in sources.iter().take(MAX_ROSTER_SOURCES).enumerate() {
        let src = normalize_source(orig_index, input);
        if primary.as_deref() == Some(src.meta.connection_id.as_str()) {
            ordered.push(src);
        } else {
            rest.push(src);
        }
    }
    ordered.extend(rest);

    let partial = ordered
        .iter()
        .any(|s| !s.meta.deferred && (!s.meta.reachable || s.meta.error.is_some()));

    let mut seen_conn = HashSet::new();
    let mut group_idx: HashMap<BackendKey, usize> = HashMap::new();
    let mut groups: Vec<Vec<Candidate<'_>>> = Vec::new();
    for (ordered_index, src) in ordered.iter().enumerate() {
        for input in sources[src.orig_index]
            .profiles
            .iter()
            .take(MAX_PROFILES_PER_SOURCE)
        {
            let profile =
                trim_non_empty(Some(&input.profile)).unwrap_or_else(|| DEFAULT_PROFILE.to_owned());
            if !seen_conn.insert((src.meta.connection_id.clone(), profile.clone())) {
                continue;
            }
            let key = match &src.meta.install_id {
                Some(id) => BackendKey::Install(id.clone(), profile.clone()),
                None => BackendKey::Connection(src.meta.connection_id.clone(), profile.clone()),
            };
            let cand = Candidate {
                ordered_index,
                orig_index: src.orig_index,
                profile,
                input,
            };
            if let Some(&idx) = group_idx.get(&key) {
                groups[idx].push(cand);
            } else if groups.len() < MAX_ROSTER_AGENTS {
                group_idx.insert(key, groups.len());
                groups.push(vec![cand]);
            }
        }
    }

    let winners: Vec<_> = groups
        .into_iter()
        .map(|g| pick_canonical(g, &ordered, primary.as_deref()))
        .collect();
    let mut counts: HashMap<String, usize> = HashMap::new();
    for row in &winners {
        *counts.entry(row.profile.clone()).or_insert(0) += 1;
    }

    let mut used = HashSet::with_capacity(winners.len());
    let mut next_suffix = HashMap::new();
    let agents = winners
        .into_iter()
        .map(|row| {
            let src = &ordered[row.ordered_index].meta;
            let dup = counts.get(row.profile.as_str()).copied().unwrap_or(0) > 1;
            let base = agent_handle(&row.profile, &src.label, dup);
            let handle = unique_handle(base, &mut used, &mut next_suffix);
            let target_profile = trim_non_empty(row.input.target_profile.as_deref())
                .unwrap_or_else(|| row.profile.clone());
            FleetAgentEntry {
                connection_id: src.connection_id.clone(),
                connection_kind: src.kind.clone(),
                connection_label: src.label.clone(),
                profile: row.profile,
                target_profile,
                handle,
                reachable: src.reachable,
                display_name: trim_non_empty(row.input.display_name.as_deref()),
                display_name_from_machine: row.input.display_name_from_machine,
                title: trim_non_empty(row.input.title.as_deref()),
                has_avatar: row.input.has_avatar,
                color: trim_non_empty(row.input.color.as_deref()),
                shape: trim_non_empty(row.input.shape.as_deref()),
                image_kind: trim_non_empty(row.input.image_kind.as_deref()),
            }
        })
        .collect();

    FleetRoster {
        agents,
        sources: ordered.into_iter().map(|s| s.meta).collect(),
        partial,
    }
}

fn normalize_source(orig_index: usize, input: &RosterSourceInput) -> NormalizedSource {
    let connection_id = trim_non_empty(Some(&input.connection_id))
        .unwrap_or_else(|| LOCAL_CONNECTION_ID.to_owned());
    let kind = match input.connection_kind.trim().to_ascii_lowercase() {
        k if k.is_empty() && connection_id == LOCAL_CONNECTION_ID => "local".to_owned(),
        k if k.is_empty() => "remote".to_owned(),
        k => k,
    };
    let label = sanitize_label(&input.connection_label, &kind, &connection_id);
    let install_id = trim_non_empty(input.install_id.as_deref());
    let raw_error = sanitize_error(input.error.as_deref());
    let deferred = input.deferred || raw_error.as_deref() == Some(CONNECT_ON_DEMAND);
    let error = if deferred {
        Some(CONNECT_ON_DEMAND.into())
    } else {
        raw_error
    };
    NormalizedSource {
        orig_index,
        meta: FleetRosterSource {
            connection_id,
            label,
            kind,
            reachable: input.reachable,
            deferred,
            error,
            needs_sign_in: input.needs_sign_in,
            install_id,
        },
    }
}

/// Carries forward secondary `prev.agents` for sources that failed transiently
/// (`!deferred && !needs_sign_in && error.is_some()` with no returned entries),
/// keeping `partial = true` while dropping removed, sign-in, or retargeted sources.
pub fn carry_forward_failed_secondary(
    prev: &FleetRoster,
    prev_targets: &HashMap<String, (u64, u64)>,
    next: FleetRoster,
    next_targets: &HashMap<String, (u64, u64)>,
) -> FleetRoster {
    let Some(primary_id) = next.sources.first().map(|s| s.connection_id.as_str()) else {
        return next;
    };
    if prev.sources.first().map(|s| s.connection_id.as_str()) != Some(primary_id) {
        return next;
    }
    let prev_sources: HashMap<&str, &FleetRosterSource> = prev
        .sources
        .iter()
        .skip(1)
        .map(|s| (s.connection_id.as_str(), s))
        .collect();
    let mut prev_agents: HashMap<&str, Vec<&FleetAgentEntry>> = HashMap::new();
    for a in prev.agents.iter().filter(|a| a.connection_id != primary_id) {
        prev_agents
            .entry(a.connection_id.as_str())
            .or_default()
            .push(a);
    }
    let next_has: HashSet<&str> = next
        .agents
        .iter()
        .map(|a| a.connection_id.as_str())
        .collect();
    let eligible = |s: &FleetRosterSource| {
        let cid = s.connection_id.as_str();
        cid != primary_id
            && !s.deferred
            && !s.needs_sign_in
            && s.error.is_some()
            && !next_has.contains(cid)
            && prev_targets.get(cid) == next_targets.get(cid)
            && prev_sources
                .get(cid)
                .is_some_and(|p| !p.deferred && !p.needs_sign_in)
            && prev_agents.contains_key(cid)
    };
    if !next.sources.iter().skip(1).any(eligible) {
        return next;
    }
    let mut next_agents: HashMap<&str, Vec<&FleetAgentEntry>> = HashMap::new();
    for a in &next.agents {
        next_agents
            .entry(a.connection_id.as_str())
            .or_default()
            .push(a);
    }
    let to_profile = |a: &FleetAgentEntry| RosterProfileInput {
        profile: a.profile.clone(),
        target_profile: (a.target_profile != a.profile).then(|| a.target_profile.clone()),
        display_name: a.display_name.clone(),
        display_name_from_machine: a.display_name_from_machine,
        title: a.title.clone(),
        has_avatar: a.has_avatar,
        color: a.color.clone(),
        shape: a.shape.clone(),
        image_kind: a.image_kind.clone(),
    };
    let inputs: Vec<RosterSourceInput> = next
        .sources
        .iter()
        .enumerate()
        .map(|(idx, s)| {
            let cid = s.connection_id.as_str();
            let carry = idx > 0 && eligible(s);
            let rows = if carry {
                prev_agents.get(cid)
            } else {
                next_agents.get(cid)
            };
            let install_id = s.install_id.clone().or_else(|| {
                carry
                    .then(|| prev_sources.get(cid)?.install_id.clone())
                    .flatten()
            });
            RosterSourceInput {
                connection_id: s.connection_id.clone(),
                connection_kind: s.kind.clone(),
                connection_label: s.label.clone(),
                install_id,
                reachable: s.reachable,
                deferred: s.deferred,
                needs_sign_in: s.needs_sign_in,
                error: s.error.clone(),
                profiles: rows.into_iter().flatten().map(|a| to_profile(a)).collect(),
            }
        })
        .collect();
    build_fleet_roster(&inputs, primary_id)
}

fn kind_priority(kind: &str) -> u8 {
    let ks = ["local", "ssh", "remote", "cloud"];
    ks.iter().position(|&k| k == kind).map_or(4, |i| i as u8)
}
fn pick_canonical<'a>(
    mut candidates: Vec<Candidate<'a>>,
    ordered: &[NormalizedSource],
    primary: Option<&str>,
) -> Candidate<'a> {
    if let Some(pid) = primary
        && let Some(pos) = candidates
            .iter()
            .position(|c| ordered[c.ordered_index].meta.connection_id == pid)
    {
        return candidates.swap_remove(pos);
    }
    let best = candidates
        .iter()
        .enumerate()
        .min_by_key(|(_, c)| {
            (
                kind_priority(&ordered[c.ordered_index].meta.kind),
                c.orig_index,
            )
        })
        .map_or(0, |(idx, _)| idx);
    candidates.swap_remove(best)
}
fn unique_handle(
    base: String,
    used: &mut HashSet<String>,
    next_suffix: &mut HashMap<String, usize>,
) -> String {
    let key = base.to_ascii_lowercase();
    if used.insert(key.clone()) {
        return base;
    }
    let start = next_suffix.get(&key).copied().unwrap_or(2);
    for suffix in start.. {
        if used.insert(format!("{key}-{suffix}")) {
            next_suffix.insert(key, suffix.saturating_add(1));
            return format!("{base}-{suffix}");
        }
    }
    base
}
fn put_opt(map: &mut Map<String, Value>, key: &str, value: &Option<String>) {
    if let Some(v) = value {
        map.insert(key.into(), json!(v));
    }
}
fn trim_non_empty(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}
fn sanitize_label(raw: &str, kind: &str, connection_id: &str) -> String {
    let cleaned = sanitize_text(raw);
    if !cleaned.is_empty() {
        return cleaned;
    }
    if kind == "local" {
        LOCAL_CONNECTION_LABEL
    } else {
        connection_id
    }
    .to_owned()
}
fn sanitize_error(raw: Option<&str>) -> Option<String> {
    let cleaned = sanitize_text(raw?);
    (!cleaned.is_empty()).then(|| cleaned.chars().take(MAX_ERROR_CHARS).collect())
}
fn sanitize_text(raw: &str) -> String {
    // 0=normal, 1=redact next word (keep bearer/basic/token), 2=bare token, 3=after auth header
    let (mut out, mut mode) = (String::with_capacity(raw.len()), 0u8);
    for (idx, part) in raw.split_whitespace().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        let after = part.trim_start_matches(TOKEN_LEAD);
        let lead = &part[..part.len() - after.len()];
        let core = after.trim_end_matches(TOKEN_TRAIL);
        let (trail, sch) = (&after[core.len()..], auth_scheme(core));
        let (body, next) = match mode {
            3 if sch > 0 => (core.to_owned(), 1),
            1 if matches!(sch, 1 | 2) => (core.to_owned(), 1),
            1 | 3 => (if core.is_empty() { "" } else { "[redacted]" }.into(), 0),
            2 if !matches!(sch, 1 | 2) => {
                let (b, n) = sanitize_core(core);
                if n > 0 || b != core {
                    (b, n)
                } else if looks_like_secret(core) {
                    ("[redacted]".into(), 0)
                } else {
                    (b, 0)
                }
            }
            _ if sch == 1 => (core.to_owned(), 1),
            _ if sch == 2 => (core.to_owned(), u8::from(trail.is_empty()) * 2),
            _ => sanitize_core(core),
        };
        out.extend([lead, &body, trail]);
        mode = next;
    }
    out
}
fn auth_scheme(token: &str) -> u8 {
    let c = token.trim_matches(['"', '\'']).to_ascii_lowercase();
    match c.as_str() {
        "bearer" | "basic" => 1,
        "token" => 2,
        "apikey" | "api-key" | "digest" | "dpop" | "oauth" | "hmac" | "hawk" => 3,
        _ => 0,
    }
}
fn is_auth_header(key: &str) -> bool {
    key.eq_ignore_ascii_case("authorization") || key.eq_ignore_ascii_case("proxy-authorization")
}
fn looks_like_secret(s: &str) -> bool {
    s.len() >= 12
        || s.bytes()
            .any(|b| b.is_ascii_digit() || b.is_ascii_uppercase() || b"_-.".contains(&b))
}
fn sanitize_core(core: &str) -> (String, u8) {
    let scrubbed = if core.contains("://") {
        strip_embedded_urls(core)
    } else {
        core.to_owned()
    };
    let (mut out, mut start) = (String::with_capacity(scrubbed.len()), 0usize);
    for (idx, ch) in scrubbed.char_indices() {
        if matches!(ch, ',' | ';' | '&' | '?' | '#') {
            let seg = &scrubbed[start..idx];
            out.push_str(redact_key_value(seg).as_ref().map_or(seg, |(r, _)| r));
            out.push(ch);
            start = idx + ch.len_utf8();
        }
    }
    let tail = &scrubbed[start..];
    let (rep, next) = redact_key_value(tail).unwrap_or_else(|| (tail.to_owned(), 0));
    out.push_str(&rep);
    (out, next)
}
fn strip_embedded_urls(core: &str) -> String {
    let bytes = core.as_bytes();
    let (mut out, mut pos) = (String::with_capacity(core.len()), 0usize);
    while let Some(rel) = core[pos..].find("://") {
        let sep = pos + rel;
        let mut s = sep;
        while s > pos
            && (bytes[s - 1].is_ascii_alphanumeric() || matches!(bytes[s - 1], b'+' | b'-' | b'.'))
        {
            s -= 1;
        }
        let quote = (s > pos && matches!(bytes[s - 1], b'"' | b'\'')).then(|| bytes[s - 1]);
        let mut e = sep + 3;
        while e < bytes.len() {
            let b = bytes[e];
            let sep = b"\"',;)]}><".contains(&b);
            if quote.map_or(sep, |q| b == q) {
                break;
            }
            e += 1;
        }
        out.push_str(&core[pos..s]);
        out.push_str(&strip_url_credentials(&core[s..e]));
        pos = e;
    }
    out.push_str(&core[pos..]);
    out
}
fn strip_url_credentials(token: &str) -> String {
    if !token.contains('\\')
        && !token.chars().any(char::is_control)
        && let Ok(u) = Url::parse(token)
    {
        let clean = u.username().is_empty()
            && u.password().is_none()
            && u.query().is_none()
            && u.fragment().is_none();
        return if clean {
            token.to_owned()
        } else {
            crate::credentials::normalize_base_url(token)
        };
    }
    let base = token.split(['?', '#']).next().unwrap_or(token);
    if let Some((scheme, rest)) = base.split_once("://") {
        let (auth, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        if let Some((_, host)) = auth.rsplit_once('@') {
            return format!("{scheme}://{host}{path}");
        }
    }
    base.to_owned()
}
fn redact_key_value(core: &str) -> Option<(String, u8)> {
    let mut off = 0usize;
    while let Some(rel) = core[off..].find(['=', ':']) {
        let sep_idx = off + rel;
        let sep = core.as_bytes()[sep_idx] as char;
        let (key_raw, val_raw) = (&core[off..sep_idx], &core[sep_idx + 1..]);
        let key = key_raw.trim_matches(['{', '[', '(', '"', '\'']);
        if SENSITIVE_KEYS
            .split(',')
            .any(|k| k.eq_ignore_ascii_case(key))
        {
            let trimmed = val_raw.trim_end_matches(['}', ']', ')']);
            let closers = &val_raw[trimmed.len()..];
            let val = trimmed.trim_matches(['"', '\'']);
            let sch = auth_scheme(val);
            let is_hdr = is_auth_header(key);
            return if val.is_empty() {
                let next = if sep == ':' && closers.is_empty() {
                    1 + u8::from(is_hdr) * 2
                } else {
                    0
                };
                Some((core.to_owned(), next))
            } else if matches!(sch, 1 | 2) || (sch == 3 && is_hdr) {
                Some((core.to_owned(), u8::from(closers.is_empty())))
            } else {
                Some((format!("{}{sep}[redacted]{closers}", &core[..sep_idx]), 0))
            };
        }
        off = sep_idx + 1;
    }
    None
}

#[cfg(test)]
#[path = "fleet_roster_tests.rs"]
mod tests;
