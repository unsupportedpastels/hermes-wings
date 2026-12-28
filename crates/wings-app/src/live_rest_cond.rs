//! Conditional-GET REST helpers built on [`HttpProxyClient::forward_conditional`].
//!
//! When the server answers `304 Not Modified` and the caller already holds a
//! parsed local copy (`skip_if_not_modified == true`), these helpers return
//! `Ok(None)` without running `serde_json::from_slice` or waking the sidebar.

use std::collections::HashMap;

use serde_json::Value;
use wings_overview::model::RoutineRowModel;
use wings_protocol::http_proxy::{HttpProxyClient, ProxyRequest};
use wings_protocol::sidebar_model::SidebarSession;

use super::{
    ProfileAppearance, clean_err, extract_array, parse_profile_appearances, parse_routines,
    profile_query, validate_segment,
};

/// Outcome of fetching a single session row (`GET /api/sessions/{id}`) for a
/// scoped `sessions.changed` delta.
pub(crate) enum SessionDetailResult {
    /// The row, from the wire or, on `304`, from the cache: another reader may have
    /// filled the cache, so an unchanged answer does not prove the sidebar shows it.
    Found(Value),
    NotFound,
    Error,
}

/// Sends a conditional `GET` request. Returns `Ok(None)` when the server answers
/// `304 Not Modified` and `skip_if_not_modified` is `true` (skipping JSON parse).
/// When `skip_if_not_modified` is `false`, a `304` still returns `Ok(Some(_))`
/// parsed from the cached body so a freshly cleared window repopulates with zero
/// response bytes transferred over the wire.
pub(crate) fn proxy_get_conditional(
    c: &HttpProxyClient,
    path: &str,
    q: Option<String>,
    lbl: &str,
    skip_if_not_modified: bool,
) -> Result<Option<Value>, String> {
    let (value, not_modified) = proxy_get_marked(c, path, q, lbl, skip_if_not_modified)?;
    debug_assert!(value.is_some() || not_modified);
    Ok(value)
}

/// Like [`proxy_get_conditional`], also reporting whether the server answered `304`.
fn proxy_get_marked(
    c: &HttpProxyClient,
    path: &str,
    q: Option<String>,
    lbl: &str,
    skip_if_not_modified: bool,
) -> Result<(Option<Value>, bool), String> {
    let req = ProxyRequest {
        method: "GET".into(),
        path: path.into(),
        query: q,
        ..Default::default()
    };
    let cond = c
        .forward_conditional(&req)
        .map_err(|e| clean_err(e, &c.connection().token))?;
    if cond.not_modified && skip_if_not_modified {
        return Ok((None, true));
    }
    if !(200..=299).contains(&cond.response.status) {
        return Err(format!(
            "{lbl} request returned HTTP {}",
            cond.response.status
        ));
    }
    serde_json::from_slice(&cond.response.body)
        .map(|v| (Some(v), cond.not_modified))
        .map_err(|_| format!("invalid {lbl} response JSON"))
}

/// Conditionally fetches `GET /api/sessions?limit=100` for `profile`; the flag is `true`
/// when the server answered `304`.
pub(crate) fn fetch_sessions_snapshot_conditional(
    c: &HttpProxyClient,
    profile: &str,
    skip_if_not_modified: bool,
) -> Result<(Option<Value>, bool), String> {
    let q =
        profile_query(profile).map_or_else(|| "limit=100".into(), |pq| format!("limit=100&{pq}"));
    let read = proxy_get_marked(
        c,
        "/api/sessions",
        Some(q),
        "sessions",
        skip_if_not_modified,
    )?;
    if let Some(list) = &read.0 {
        let agent = if profile.trim().is_empty() {
            "default"
        } else {
            profile.trim()
        };
        crate::damaged_chats::note(&c.connection().url, Some(agent), list);
    }
    Ok(read)
}

/// Reads the most recently used chats, for `changed` chats that changed together. Empty when
/// the list cannot be read.
pub(crate) fn fetch_recent_rows(
    c: &HttpProxyClient,
    profile: &str,
    changed: usize,
) -> HashMap<String, Value> {
    let limit = (changed + 16).clamp(20, 100);
    let mut q = format!("limit={limit}&order=recent");
    if let Some(pq) = profile_query(profile) {
        q = format!("{q}&{pq}");
    }
    let Ok(Some(mut list)) = proxy_get_conditional(c, "/api/sessions", Some(q), "sessions", false)
    else {
        return HashMap::new();
    };
    let Value::Array(rows) = list["sessions"].take() else {
        return HashMap::new();
    };
    let keyed = |r: Value| Some((r["id"].as_str()?.to_owned(), r));
    rows.into_iter().filter_map(keyed).collect()
}

/// Outcome of reading one agent's project list over HTTP.
pub(crate) enum ProjectsTree {
    Read(Value),
    /// `304`, and the caller holds the list it stands for.
    Unchanged,
    /// This gateway cannot answer for one agent: ask over RPC, also next time.
    NoRoute,
    Failed,
}

/// Conditionally fetches `GET /api/profiles/projects/tree` for `profile`.
pub(crate) fn fetch_projects_tree(
    c: &HttpProxyClient,
    profile: &str,
    has_local: bool,
) -> ProjectsTree {
    let req = ProxyRequest {
        method: "GET".into(),
        path: "/api/profiles/projects/tree".into(),
        query: Some(profile_query(profile).unwrap_or_else(|| "profile=default".into())),
        ..Default::default()
    };
    let Ok(cond) = c.forward_conditional(&req) else {
        return ProjectsTree::Failed;
    };
    if cond.not_modified && has_local {
        return ProjectsTree::Unchanged;
    }
    match cond.response.status {
        200..=299 => {}
        400..=499 => return ProjectsTree::NoRoute,
        _ => return ProjectsTree::Failed,
    }
    let Ok(value) = serde_json::from_slice::<Value>(&cond.response.body) else {
        return ProjectsTree::NoRoute;
    };
    // Gateways that ignore `profile` and would send every agent's projects also send no
    // `mergeKey`: both came with the same change.
    match value["projects"].as_array() {
        Some(rows) if rows.iter().all(|r| r["mergeKey"].is_string()) => {}
        _ => return ProjectsTree::NoRoute,
    }
    let failed = value["errors"].as_array().is_some_and(|e| !e.is_empty());
    if failed {
        ProjectsTree::Failed
    } else {
        ProjectsTree::Read(value)
    }
}

/// Do not publish job routing data from the worker. A superseded reply owns neither
/// the rows nor the profile overrides used by their switches.
pub(crate) struct RoutinePage {
    pub rows: Vec<RoutineRowModel>,
    raw: Value,
}
impl RoutinePage {
    pub fn jobs(&self) -> &[Value] {
        extract_array(&self.raw, "jobs")
    }
}

/// Conditionally fetches `GET /api/cron/jobs?profile=...` for `profile`.
pub(crate) fn fetch_routines_conditional(
    c: &HttpProxyClient,
    profile: &str,
    skip_if_not_modified: bool,
) -> Result<Option<RoutinePage>, String> {
    let Some(val) = proxy_get_conditional(
        c,
        "/api/cron/jobs",
        profile_query(profile),
        "routines",
        skip_if_not_modified,
    )?
    else {
        return Ok(None);
    };
    Ok(Some(RoutinePage {
        rows: parse_routines(&val),
        raw: val,
    }))
}

/// Conditionally fetches `GET /api/profiles`.
pub(crate) fn fetch_profile_appearances_conditional(
    c: &HttpProxyClient,
    skip_if_not_modified: bool,
) -> Result<Option<HashMap<String, ProfileAppearance>>, String> {
    let Some(val) =
        proxy_get_conditional(c, "/api/profiles", None, "profiles", skip_if_not_modified)?
    else {
        return Ok(None);
    };
    Ok(Some(take_listing(&c.connection().url, &val)))
}

/// Takes over every agent the gateway at `url` has.
pub(crate) fn take_listing(url: &str, listing: &Value) -> HashMap<String, ProfileAppearance> {
    crate::device_consent::after_listing(url, listing);
    parse_profile_appearances(listing)
}

/// Cross-profile pinned rows grouped by profile name.
pub(crate) type ProfilePinnedRows = Vec<(String, Vec<SidebarSession>)>;
/// Outcome of conditionally fetching per-profile usage counts and pinned rows.
pub(crate) type SidebarUsageResult = (
    Option<HashMap<String, usize>>,
    Option<ProfilePinnedRows>,
    bool,
);

/// Conditionally fetches per-profile usage counts and cross-profile pinned rows
/// via `GET /api/profiles/sessions/sidebar` (falling back to `/api/profiles/sessions`).
pub(crate) fn fetch_sidebar_usage_and_pinned_conditional(
    http: &HttpProxyClient,
    active_profile: &str,
    skip: bool,
) -> SidebarUsageResult {
    use crate::live_project::pinned::{
        PROFILES_SESSIONS_PATH, PROFILES_SESSIONS_QUERY, SIDEBAR_USAGE_PATH, SIDEBAR_USAGE_QUERY,
        parse_profile_usage, parse_profiles_pinned, parse_sidebar_pinned,
    };
    if let Ok(opt) = proxy_get_conditional(
        http,
        SIDEBAR_USAGE_PATH,
        Some(SIDEBAR_USAGE_QUERY.into()),
        "profiles sidebar",
        skip,
    ) {
        return opt.map_or((None, None, true), |v| {
            crate::damaged_chats::note(&http.connection().url, None, &v);
            (
                Some(parse_profile_usage(&v)),
                Some(parse_sidebar_pinned(&v, active_profile)),
                true,
            )
        });
    }
    match proxy_get_conditional(
        http,
        PROFILES_SESSIONS_PATH,
        Some(PROFILES_SESSIONS_QUERY.into()),
        "profiles sessions",
        skip,
    ) {
        Ok(None) => (None, None, true),
        Ok(Some(v)) => {
            crate::damaged_chats::note(&http.connection().url, None, &v);
            (None, Some(parse_profiles_pinned(&v, active_profile)), true)
        }
        Err(_) => (None, None, false),
    }
}

/// Parses one archived session JSON row into `(SidebarSession, tokens, cost_usd)`.
pub(crate) fn parse_archived_entry(
    item: &Value,
    prof: &str,
    conn: &str,
) -> Option<(SidebarSession, u64, f64)> {
    let mut s: SidebarSession = serde_json::from_value(item.clone()).ok()?;
    if s.id.trim().is_empty() || !s.archived {
        return None;
    }
    s.profile.get_or_insert_with(|| prof.to_owned());
    if !conn.trim().is_empty() {
        s.connection_id.get_or_insert_with(|| conn.to_owned());
    }
    let u = |k| item[k].as_u64().unwrap_or(0);
    let tokens = item["total_tokens"]
        .as_u64()
        .unwrap_or_else(|| u("input_tokens").saturating_add(u("output_tokens")));
    let ck = ["cost_usd", "actual_cost_usd", "estimated_cost_usd"];
    let cost = ck.into_iter().find_map(|k| item[k].as_f64()).unwrap_or(0.0);
    Some((s, tokens, cost))
}

/// Conditionally fetches one page of archived sessions, returning `Ok(None)` on
/// `304 Not Modified` when `skip_if_not_modified` is true.
pub(crate) fn fetch_archived_page(
    http: &HttpProxyClient,
    encoded_profile: &str,
    limit: usize,
    offset: usize,
    skip_if_not_modified: bool,
) -> Result<Option<Value>, String> {
    let q = format!(
        "limit={limit}&offset={offset}&min_messages=0&archived=only&order=recent&profile={encoded_profile}"
    );
    proxy_get_conditional(
        http,
        "/api/profiles/sessions",
        Some(q),
        "archived sessions",
        skip_if_not_modified,
    )
}

/// Fetches a single session row via `GET /api/sessions/{id}` for in-place delta patching.
/// The row carries the system prompt, but gzip and the `ETag` keep that small, and looking up
/// one row costs the gateway a tenth of the list search that could leave the prompt out.
pub(crate) fn fetch_session_detail(
    c: &HttpProxyClient,
    profile: &str,
    session_id: &str,
) -> SessionDetailResult {
    let enc = match validate_segment(session_id, "session") {
        Ok(v) => v,
        Err(_) => return SessionDetailResult::Error,
    };
    let req = ProxyRequest {
        method: "GET".into(),
        path: format!("/api/sessions/{enc}"),
        query: profile_query(profile),
        ..Default::default()
    };
    let cond = match c.forward_conditional(&req) {
        Ok(r) => r,
        Err(_) => return SessionDetailResult::Error,
    };
    if cond.response.status == 404 {
        return SessionDetailResult::NotFound;
    }
    if !(200..=299).contains(&cond.response.status) {
        return SessionDetailResult::Error;
    }
    match serde_json::from_slice::<Value>(&cond.response.body) {
        Ok(val) => SessionDetailResult::Found(val),
        Err(_) => SessionDetailResult::Error,
    }
}
