//! Background REST helpers and shared Tokio runtime for live gateway reads
//! and mutations that live outside `wings_protocol::core::Client` (routines,
//! durable pinned flags, projects RPC parsing, and lazy link previews).

use std::collections::hash_map::RandomState;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use tokio::runtime::{Builder, Runtime};
use wings_overview::model::RoutineRowModel;
#[cfg(test)]
use wings_protocol::api::Connection;
use wings_protocol::http_proxy::{HttpProxyClient, ProxyRequest, ProxyResponse};
use wings_protocol::link_previews::{
    GitHubPrRef, LinearIssueRef, LinkPreviewClient, parse_github_pr_url, parse_linear_issue_url,
};
use wings_protocol::sidebar_model::{PortalProject, SidebarSession};

use crate::runtime::sanitize_error_message;
#[cfg(test)]
use crate::workspace_actions::routine_toggle::record_routine_profiles;
use crate::workspace_actions::routine_toggle::strip_bot_namespace;
#[path = "live_rest_cond.rs"]
pub(crate) mod cond;
#[path = "live_rest_jobs.rs"]
pub(crate) mod jobs;

static SHARED_RT: OnceLock<Option<Runtime>> = OnceLock::new();
static LINK_CLIENT: OnceLock<Option<Arc<LinkPreviewClient>>> = OnceLock::new();
static NEXT_REQUEST_ID: AtomicU64 = AtomicU64::new(1);

/// Returns the lazily initialized background Tokio runtime used to poll
/// `wings-protocol` async helpers (`local_attach`, `LinkPreviewClient`).
pub(crate) fn shared_runtime() -> Option<&'static Runtime> {
    SHARED_RT
        .get_or_init(|| {
            Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("wings-app-rt")
                .enable_all()
                .build()
                .ok()
        })
        .as_ref()
}
pub(crate) fn link_preview_client() -> Result<Arc<LinkPreviewClient>, String> {
    LINK_CLIENT
        .get_or_init(|| LinkPreviewClient::new().ok().map(Arc::new))
        .clone()
        .ok_or_else(|| "link preview client unavailable".to_owned())
}
pub(crate) fn clear_link_preview_cache() {
    if let Some(Some(c)) = LINK_CLIENT.get() {
        c.clear_cache();
    }
    crate::link_preview_store::note_client_cleared();
}
fn next_request_id() -> String {
    let (seq, pid) = (
        NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed),
        std::process::id(),
    );
    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let hash = |v: (u128, u32)| RandomState::new().hash_one(v).to_le_bytes();
    let mut b = [0u8; 16];
    b[..8].copy_from_slice(&hash((ns, pid ^ seq as u32)));
    b[8..].copy_from_slice(&hash((
        ns.wrapping_add(u128::from(seq)),
        pid.rotate_left(13),
    )));
    (b[6], b[8]) = ((b[6] & 0x0f) | 0x40, (b[8] & 0x3f) | 0x80);
    let mut out = String::with_capacity(36);
    for (i, x) in b.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            out.push('-');
        }
        let _ = write!(out, "{x:02x}");
    }
    out
}
/// Minimal RFC 3986 percent-encoder for query parameter values and path segments.
pub(crate) fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}
fn clean_err(err: impl std::fmt::Display, secret: &str) -> String {
    sanitize_error_message(&err.to_string(), &[secret])
}
fn fwd(c: &HttpProxyClient, req: &ProxyRequest) -> Result<ProxyResponse, String> {
    c.forward(req)
        .map_err(|e| clean_err(e, &c.connection().token))
}
fn validate_segment(raw: &str, kind: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || matches!(trimmed, "." | "..") {
        return Err(format!("Invalid {kind} ID"));
    }
    Ok(percent_encode(raw))
}
fn profile_query(profile: &str) -> Option<String> {
    session_profile_param(profile).map(|p| format!("profile={}", percent_encode(p)))
}
fn extract_array<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .as_array()
        .or_else(|| value.get(key).and_then(Value::as_array))
        .map_or(&[], Vec::as_slice)
}

pub(crate) fn proxy_get(
    c: &HttpProxyClient,
    path: &str,
    q: Option<String>,
    lbl: &str,
) -> Result<Value, String> {
    cond::proxy_get_conditional(c, path, q, lbl, false).map(Option::unwrap_or_default)
}

/// Agent visual appearance parsed from `GET /api/profiles` or `profiles.list`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProfileAppearance {
    pub color: Option<String>,
    pub shape: Option<String>,
    pub image_kind: Option<String>,
    pub image: Option<String>,
    pub has_avatar: bool,
}
fn non_empty_str(v: &Value) -> Option<String> {
    v.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}
fn clean_version_str(v: &Value) -> Option<String> {
    non_empty_str(v).filter(|s| !s.eq_ignore_ascii_case("unknown"))
}

/// Extracts the gateway version from `GET /api/status` or `GET /api/health`,
/// ignoring blanks and `"unknown"` (`519585b:version-status.ts:174`).
pub(crate) fn parse_server_version(v: &Value) -> Option<String> {
    ["display_version", "displayVersion", "version"]
        .iter()
        .find_map(|k| clean_version_str(&v[k]))
}

/// Reads the gateway version via `GET /api/status`, falling back to `GET /api/health`
/// (`c78524ca:status.py:157-168,542,670`) when `/api/status` fails or omits it.
pub(crate) fn fetch_server_version(c: &HttpProxyClient) -> Result<Option<String>, String> {
    let status = proxy_get(c, "/api/status", None, "status").map(|v| parse_server_version(&v));
    if let Ok(Some(ver)) = status {
        return Ok(Some(ver));
    }
    match proxy_get(c, "/api/health", None, "health") {
        Ok(v) => Ok(parse_server_version(&v)),
        Err(_) => status,
    }
}

/// Extracts `ui_meta["hermes-bots"]` appearance fields and `has_avatar` from a
/// `GET /api/profiles` or `profiles.list` payload.
pub(crate) fn parse_profile_appearances(value: &Value) -> HashMap<String, ProfileAppearance> {
    extract_array(value, "profiles")
        .iter()
        .filter_map(|e| {
            let name = non_empty_str(&e["name"])?;
            let m = &e["ui_meta"]["hermes-bots"];
            let a = ProfileAppearance {
                color: non_empty_str(&m["color"]).or_else(|| non_empty_str(&e["color"])),
                shape: non_empty_str(&m["shape"]).or_else(|| non_empty_str(&e["shape"])),
                image_kind: non_empty_str(&m["imageKind"]),
                image: non_empty_str(&m["image"]).or_else(|| non_empty_str(&e["image"])),
                has_avatar: e["has_avatar"].as_bool() == Some(true),
            };
            let any = a.has_avatar
                || a.color.is_some()
                || a.shape.is_some()
                || a.image_kind.is_some()
                || a.image.is_some();
            any.then_some((name, a))
        })
        .collect()
}

/// Fetches profile appearance metadata via `GET /api/profiles`.
///
/// Note: `GET /api/profiles` includes `ui_meta["hermes-bots"]` (`color`,
/// `shape`, `imageKind`); `has_avatar` and avatar photo bytes ride WS RPC
/// `profiles.list` / `profiles.get_asset` (`{ asset: "avatar", name }`).
#[cfg(test)]
pub(crate) fn fetch_profile_appearances(
    c: &HttpProxyClient,
) -> Result<HashMap<String, ProfileAppearance>, String> {
    proxy_get(c, "/api/profiles", None, "profiles").map(|v| parse_profile_appearances(&v))
}

/// Parses cron routines from `GET /api/cron/jobs` (`job-state.ts:18-22`, `routine-model.ts:49-53`).
pub(crate) fn parse_routines(val: &Value) -> Vec<RoutineRowModel> {
    extract_array(val, "jobs")
        .iter()
        .filter_map(|e| {
            let id = non_empty_str(&e["id"])?;
            let raw_name = non_empty_str(&e["name"]).unwrap_or_else(|| id.clone());
            let name = strip_bot_namespace(&raw_name).to_owned();
            let sched = e["schedule_display"].as_str().or(e["schedule"].as_str());
            let state = e["state"].as_str().map(str::trim).filter(|s| !s.is_empty());
            let enabled = state.map_or_else(
                || e["enabled"].as_bool().unwrap_or(true),
                |s| !matches!(s, "paused" | "disabled"),
            );
            let failed =
                e["failure_streak"].as_u64().unwrap_or(0) > 0 || e["last_status"] == "error";
            Some(RoutineRowModel {
                id,
                name,
                schedule_label: sched.unwrap_or("Scheduled").into(),
                enabled,
                last_run_label: e["last_status"].as_str().map(|s| format!("Last: {s}")),
                failed,
                overdue: false,
                result: crate::notif_items::routine_result(e),
            })
        })
        .collect()
}
/// Fetches cron routines for `profile` via `GET /api/cron/jobs?profile=...`.
#[cfg(test)]
pub(crate) fn fetch_routines(c: &HttpProxyClient, p: &str) -> Result<Vec<RoutineRowModel>, String> {
    let val = proxy_get(c, "/api/cron/jobs", profile_query(p), "routines")?;
    record_routine_profiles(&c.connection().url, p, extract_array(&val, "jobs"));
    Ok(parse_routines(&val))
}

/// Pauses or resumes `job_id` via `POST /api/cron/jobs/<id>/{pause,resume}`.
pub(crate) fn toggle_routine(
    c: &HttpProxyClient,
    profile: &str,
    job_id: &str,
    enable: bool,
) -> Result<(), String> {
    let (enc, verb) = (
        validate_segment(job_id, "routine")?,
        if enable { "resume" } else { "pause" },
    );
    let req = ProxyRequest {
        method: "POST".into(),
        path: format!("/api/cron/jobs/{enc}/{verb}"),
        query: profile_query(profile),
        ..Default::default()
    };
    let status = fwd(c, &req)?.status;
    (200..=299)
        .contains(&status)
        .then_some(())
        .ok_or_else(|| format!("routine toggle returned HTTP {status}"))
}

/// Fetches the parsed session list snapshot for `profile` via `GET /api/sessions?limit=100`
/// (capped at `limit=100` to match `Query(ge=0, le=100)`; server sets `include_pinned=True`).
pub(crate) fn fetch_sessions_snapshot(c: &HttpProxyClient, profile: &str) -> Result<Value, String> {
    let q =
        profile_query(profile).map_or_else(|| "limit=100".into(), |pq| format!("limit=100&{pq}"));
    proxy_get(c, "/api/sessions", Some(q), "sessions")
}

/// Reads durable pinned session IDs for `profile` via `fetch_sessions_snapshot`.
pub(crate) fn fetch_pinned_sessions(
    c: &HttpProxyClient,
    profile: &str,
) -> Result<HashSet<String>, String> {
    let val = fetch_sessions_snapshot(c, profile)?;
    Ok(extract_array(&val, "sessions")
        .iter()
        .filter(|r| r["pinned"].as_bool() == Some(true))
        .filter_map(|r| non_empty_str(&r["id"]).or_else(|| non_empty_str(&r["session_id"])))
        .collect())
}

/// Outcome error for optimistic-concurrency session mutations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SessionMutationError {
    Conflict,
    Failed(String),
}
impl SessionMutationError {
    pub(crate) fn is_not_found(&self) -> bool {
        matches!(self, Self::Failed(m) if m == "Session no longer exists")
    }
}

use SessionMutationError::{Conflict, Failed};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MutationSnapshot {
    expected_revision: u64,
    expected_generation: Option<u64>,
}
fn session_profile_param(profile: &str) -> Option<&str> {
    let trimmed = profile.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}
fn validate_session_id(session_id: &str) -> Result<String, SessionMutationError> {
    validate_segment(session_id, "session").map_err(SessionMutationError::Failed)
}
fn build_snapshot_request(encoded_id: &str, profile: &str) -> ProxyRequest {
    ProxyRequest {
        method: "GET".into(),
        path: format!("/api/sessions/{encoded_id}/mutation-snapshot"),
        query: profile_query(profile),
        ..Default::default()
    }
}
fn session_gone() -> SessionMutationError {
    Failed("Session no longer exists".into())
}
fn parse_mutation_snapshot(snap: &Value) -> Result<MutationSnapshot, SessionMutationError> {
    let bad = || Failed("invalid mutation snapshot JSON".into());
    let obj = snap.as_object().ok_or_else(bad)?;
    if obj.get("exists").and_then(Value::as_bool) == Some(false) {
        return Err(session_gone());
    }
    let non_null = |k: &str| obj.get(k).filter(|v| !v.is_null());
    let expected_revision = ["runtime_revision", "revision", "expected_revision"]
        .into_iter()
        .find_map(non_null)
        .and_then(Value::as_u64)
        .ok_or_else(bad)?;
    let gen_val = obj
        .get("runtime_generation")
        .or_else(|| non_null("generation").or_else(|| non_null("expected_generation")));
    let expected_generation = match gen_val {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_u64().ok_or_else(bad)?),
    };
    Ok(MutationSnapshot {
        expected_revision,
        expected_generation,
    })
}
fn fetch_mutation_snapshot(
    c: &HttpProxyClient,
    p: &str,
    id: &str,
) -> Result<Option<MutationSnapshot>, SessionMutationError> {
    let r = fwd(c, &build_snapshot_request(id, p)).map_err(Failed)?;
    if r.status == 404 {
        return Ok(None);
    }
    if !(200..=299).contains(&r.status) {
        return Err(Failed(format!(
            "mutation snapshot returned HTTP {}",
            r.status
        )));
    }
    let snap: Value = serde_json::from_slice(&r.body)
        .map_err(|_| Failed("invalid mutation snapshot JSON".into()))?;
    if snap["exists"].as_bool() == Some(false) {
        return Ok(None);
    }
    parse_mutation_snapshot(&snap).map(Some)
}
fn build_patch_payload(p: &str, fs: &[(&str, Value)], rid: String, s: MutationSnapshot) -> Value {
    let mut m = serde_json::Map::from_iter([
        ("request_id".into(), rid.into()),
        ("expected_revision".into(), s.expected_revision.into()),
    ]);
    m.extend(fs.iter().map(|(k, v)| ((*k).into(), v.clone())));
    if let Some(prof) = session_profile_param(p) {
        m.insert("profile".into(), prof.into());
    }
    if let Some(g) = s.expected_generation {
        m.insert("expected_generation".into(), g.into());
    }
    Value::Object(m)
}
fn build_delete_request(
    id: &str,
    p: &str,
    rid: &str,
    s: MutationSnapshot,
    keep_pinned: bool,
) -> ProxyRequest {
    let mut qs: Vec<String> = profile_query(p).into_iter().collect();
    qs.push(format!("request_id={}", percent_encode(rid)));
    qs.push(format!("expected_revision={}", s.expected_revision));
    if let Some(g) = s.expected_generation {
        qs.push(format!("expected_generation={g}"));
    }
    if keep_pinned {
        qs.push("keep_pinned=true".into());
    }
    ProxyRequest {
        method: "DELETE".into(),
        path: format!("/api/sessions/{id}"),
        query: Some(qs.join("&")),
        ..Default::default()
    }
}
fn map_mutation_status(op: &str, status: u16) -> Result<(), SessionMutationError> {
    match status {
        404 => Err(session_gone()),
        409 => Err(Conflict),
        200..=299 => Ok(()),
        _ => Err(Failed(format!("{op} returned HTTP {status}"))),
    }
}

fn mutation_error_text(err: SessionMutationError) -> String {
    match err {
        Conflict => "mutation conflict (HTTP 409)".into(),
        Failed(msg) => msg,
    }
}

fn patch_session_fields(
    c: &HttpProxyClient,
    p: &str,
    sid: &str,
    op: &str,
    fields: &[(&str, Value)],
) -> Result<(), SessionMutationError> {
    let id = validate_session_id(sid)?;
    let snap = fetch_mutation_snapshot(c, p, &id)?.ok_or_else(session_gone)?;
    let payload = build_patch_payload(p, fields, next_request_id(), snap);
    let body = serde_json::to_vec(&payload)
        .map_err(|_| Failed(format!("failed to encode {op} payload")))?;
    let req = ProxyRequest {
        method: "PATCH".into(),
        path: format!("/api/sessions/{id}"),
        content_type: Some("application/json".into()),
        body,
        ..Default::default()
    };
    map_mutation_status(op, fwd(c, &req).map_err(Failed)?.status)
}
/// Patches one sidebar/metadata field via `mutation-snapshot` + `PATCH /api/sessions/<id>`.
pub(crate) fn patch_session_field(
    c: &HttpProxyClient,
    p: &str,
    sid: &str,
    op: &str,
    field: (&str, Value),
) -> Result<(), SessionMutationError> {
    patch_session_fields(c, p, sid, op, &[field])
}
/// Archives or restores a session via `mutation-snapshot` + `PATCH /api/sessions/<id>`.
pub(crate) fn set_session_archived(
    c: &HttpProxyClient,
    p: &str,
    sid: &str,
    archived: bool,
) -> Result<(), SessionMutationError> {
    let op = if archived { "archive" } else { "unarchive" };
    let fs = [("archived", json!(archived)), ("pinned", json!(false))];
    patch_session_fields(c, p, sid, op, &fs[..1 + usize::from(archived)])
}
/// Persists a session pin toggle via `mutation-snapshot` + `PATCH /api/sessions/<id>`.
pub(crate) fn toggle_pin_session(
    c: &HttpProxyClient,
    p: &str,
    sid: &str,
    pinned: bool,
) -> Result<bool, String> {
    let f = ("pinned", json!(pinned));
    patch_session_field(c, p, sid, "pin update", f)
        .map(|()| pinned)
        .map_err(mutation_error_text)
}
/// Renames a session via `mutation-snapshot` + `PATCH /api/sessions/<id>`.
pub(crate) fn rename_session(
    c: &HttpProxyClient,
    p: &str,
    sid: &str,
    title: &str,
) -> Result<(), SessionMutationError> {
    patch_session_field(c, p, sid, "rename", ("title", json!(title)))
}
fn map_delete_status(status: u16) -> Result<(), SessionMutationError> {
    if status == 404 {
        Ok(())
    } else {
        map_mutation_status("delete", status)
    }
}
/// Deletes a session via `mutation-snapshot` + `DELETE /api/sessions/<id>` (`2xx`/`404` ok, `409` conflict).
pub(crate) fn delete_session(
    c: &HttpProxyClient,
    sid: &str,
    p: &str,
    keep_pinned: bool,
) -> Result<(), SessionMutationError> {
    let id = validate_session_id(sid)?;
    let Some(snap) = fetch_mutation_snapshot(c, p, &id)? else {
        return Ok(());
    };
    let req = build_delete_request(&id, p, &next_request_id(), snap, keep_pinned);
    let r = fwd(c, &req).map_err(Failed)?;
    map_delete_status(r.status)
}
pub(crate) fn parse_projects_response(value: &Value, default_profile: &str) -> Vec<PortalProject> {
    let Some(list) = value
        .as_array()
        .or_else(|| value["projects"].as_array())
        .or_else(|| value["items"].as_array())
    else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|item| {
            let mut p = serde_json::from_value::<PortalProject>(item.clone()).ok()?;
            if p.id.trim().is_empty() {
                return None;
            }
            if p.name.trim().is_empty() {
                p.name = item["label"].as_str().unwrap_or_default().to_owned();
            }
            if p.primary_path.is_none() {
                p.primary_path = item["path"].as_str().map(str::to_owned);
            }
            if p.profile.is_none() && !default_profile.trim().is_empty() {
                p.profile = Some(default_profile.to_owned());
            }
            if p.slug.trim().is_empty() {
                p.slug = p.id.clone();
            }
            Some(p)
        })
        .collect()
}

/// Parses a `projects.project_sessions` RPC payload into deduplicated
/// [`SidebarSession`] entries stamped with `project_id`, `profile`, and `connection_id`.
pub(crate) fn parse_project_sessions_response(
    value: &Value,
    project_id: &str,
    profile: &str,
    connection_id: &str,
) -> Vec<SidebarSession> {
    let mut raw = Vec::new();
    if let Some(arr) = value.as_array() {
        raw.extend(arr);
    } else {
        raw.extend(extract_array(value, "sessions"));
        let proj = &value["project"];
        for k in ["previewSessions", "sessions", "shelfSessions"] {
            raw.extend(extract_array(proj, k));
        }
        for repo in extract_array(proj, "repos") {
            for grp in extract_array(repo, "groups") {
                raw.extend(extract_array(grp, "sessions"));
            }
        }
    }
    let mut seen = HashSet::with_capacity(raw.len());
    raw.into_iter()
        .filter_map(|item| {
            let mut s = serde_json::from_value::<SidebarSession>(item.clone()).ok()?;
            (!s.id.trim().is_empty() && seen.insert(s.id.clone())).then(|| {
                s.project_id.get_or_insert_with(|| project_id.to_owned());
                if s.profile.is_none() && !profile.trim().is_empty() {
                    s.profile = Some(profile.to_owned());
                }
                if s.connection_id.is_none() && !connection_id.trim().is_empty() {
                    s.connection_id = Some(connection_id.to_owned());
                }
                s
            })
        })
        .collect()
}

pub(crate) fn parse_pr_ref(key_or_url: &str) -> Option<GitHubPrRef> {
    if let Some(parsed) = parse_github_pr_url(key_or_url) {
        return Some(parsed);
    }
    let (repo_part, num_part) = key_or_url.trim().split_once('#')?;
    let (owner, repo) = repo_part.split_once('/')?;
    let number: u32 = num_part.parse().ok()?;
    if owner.is_empty() || repo.is_empty() || repo.contains('/') {
        return None;
    }
    Some(GitHubPrRef {
        owner: owner.into(),
        repo: repo.into(),
        number,
        subpath: String::new(),
        fragment: String::new(),
    })
}

pub(crate) fn parse_linear_ref(key_or_url: &str) -> Option<LinearIssueRef> {
    if let Some(parsed) = parse_linear_issue_url(key_or_url) {
        return Some(parsed);
    }
    let (ws, id) = key_or_url.trim().split_once('/')?;
    if ws.is_empty() || id.is_empty() || id.contains('/') {
        return None;
    }
    Some(LinearIssueRef {
        workspace: ws.into(),
        identifier: id.to_ascii_uppercase(),
        slug: String::new(),
        fragment: String::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install_test_guards;

    fn snap(expected_revision: u64, expected_generation: Option<u64>) -> MutationSnapshot {
        MutationSnapshot {
            expected_revision,
            expected_generation,
        }
    }

    fn is_uuid_v4(s: &str) -> bool {
        let b = s.as_bytes();
        b.len() == 36
            && [8, 13, 18, 23].into_iter().all(|i| b[i] == b'-')
            && b[14] == b'4'
            && matches!(b[19], b'8' | b'9' | b'a' | b'b')
            && b.iter()
                .enumerate()
                .all(|(i, c)| matches!(i, 8 | 13 | 18 | 23) || c.is_ascii_hexdigit())
    }

    #[test]
    fn request_id_generates_fresh_uuid_v4() {
        install_test_guards();
        let (a, b) = (next_request_id(), next_request_id());
        assert!(is_uuid_v4(&a) && is_uuid_v4(&b) && a != b, "a={a} b={b}");
    }

    #[test]
    fn parse_mutation_snapshot_prefers_canonical_fields_and_checks_exists() {
        install_test_guards();
        let pm = |p| parse_mutation_snapshot(&serde_json::from_str(p).unwrap());
        let a = r#"{"exists":true,"runtime_revision":12,"runtime_generation":3,"revision":1,"generation":0,"expected_revision":2,"expected_generation":4}"#;
        let b = r#"{"exists":true,"runtime_revision":7,"runtime_generation":2}"#;
        let c = r#"{"exists":true,"runtime_revision":5,"runtime_generation":null,"generation":9}"#;
        let d = r#"{"expected_revision":9,"expected_generation":6}"#;
        let g = r#"{"session_id":"s-gone","exists":false,"runtime_revision":0,"runtime_generation":null}"#;
        assert!(pm(a) == Ok(snap(12, Some(3))) && pm(b) == Ok(snap(7, Some(2))));
        assert!(pm(c) == Ok(snap(5, None)) && pm(d) == Ok(snap(9, Some(6))));
        assert!(pm(r#"{"revision":4,"generation":2}"#) == Ok(snap(4, Some(2))));
        assert_eq!(pm(g), Err(session_gone()));
    }

    fn proxy_client(url: String) -> HttpProxyClient {
        let mut c = Connection::default();
        (c.url, c.token) = (url, String::new());
        HttpProxyClient::new(c).expect("build proxy client")
    }

    #[test]
    fn mutation_rejects_empty_and_dot_session_ids_fail_closed() {
        install_test_guards();
        let c = proxy_client("http://127.0.0.1:1".into());
        let (msg, err) = ("Invalid session ID", Failed("Invalid session ID".into()));
        for bad in ["", "   ", ".", "..", " . ", " .. "] {
            assert_eq!(validate_session_id(bad), Err(err.clone()), "{bad:?}");
            assert_eq!(rename_session(&c, "default", bad, "T"), Err(err.clone()));
            let ar = set_session_archived(&c, "default", bad, true);
            assert_eq!(ar, Err(err.clone()));
            assert_eq!(delete_session(&c, bad, "default", false), Err(err.clone()));
            let tp = toggle_pin_session(&c, "default", bad, true);
            assert_eq!(tp, Err(msg.into()));
        }
        assert_eq!(validate_session_id("a/b c").as_deref(), Ok("a%2Fb%20c"));
    }

    #[test]
    fn mutation_requests_omit_empty_profile_and_null_generation() {
        install_test_guards();
        assert_eq!(profile_query("default").as_deref(), Some("profile=default"));
        assert!(profile_query("  ").is_none());
        let ce = clean_err("Bearer secret-99 bare-tok-42", "bare-tok-42");
        assert!(ce.contains("[redacted]") && !ce.contains("secret-99") && !ce.contains("bare-tok"));
        let sq = |p| build_snapshot_request("s-1", p).query;
        assert!(sq("").is_none() && sq("   ").is_none());
        assert_eq!(sq("work space").as_deref(), Some("profile=work%20space"));
        let rid = "00000000-0000-4000-8000-000000000001";
        let pm = build_patch_payload("", &[("title", json!("Hi"))], rid.into(), snap(4, None));
        assert!(pm.get("profile").is_none() && pm.get("expected_generation").is_none());
        assert!(pm["request_id"] == rid && pm["expected_revision"] == 4);
        let pin = [("pinned", json!(true))];
        let pf = build_patch_payload("default", &pin, rid.into(), snap(3, Some(2)));
        assert!(pf["profile"] == "default" && pf["request_id"] == rid);
        assert!(pf["expected_revision"] == 3 && pf["expected_generation"] == 2);
        let dm = build_delete_request("s-1", " ", rid, snap(4, None), false);
        let q1 = format!("request_id={rid}&expected_revision=4");
        assert!(dm.method == "DELETE" && dm.body.is_empty() && dm.query.as_deref() == Some(&q1));
        let df = build_delete_request("s-1", "ops", rid, snap(3, Some(2)), true);
        let want = format!(
            "profile=ops&request_id={rid}&expected_revision=3&expected_generation=2&keep_pinned=true"
        );
        assert_eq!(df.query.as_deref(), Some(want.as_str()));
        assert!(map_delete_status(200).is_ok() && map_delete_status(404).is_ok());
        assert_eq!(map_delete_status(409), Err(Conflict));
        assert!(matches!(map_delete_status(500), Err(Failed(_))));
        let e404 = map_mutation_status("rename", 404).unwrap_err();
        assert!(e404.is_not_found());
        let pv = |s| parse_server_version(&serde_json::from_str(s).unwrap());
        let (v1, v2) = (
            r#"{"displayVersion":"1.2.3"}"#,
            r#"{"display_version":"unknown","version":"1.0.4"}"#,
        );
        assert!(pv(v1).as_deref() == Some("1.2.3") && pv(v2).as_deref() == Some("1.0.4"));
        assert_eq!(pv(r#"{"version":"UNKNOWN"}"#), None);
    }

    #[test]
    fn fetch_server_version_falls_back_to_health() {
        use std::io::{Read, Write};
        install_test_guards();
        let rsp = |code, body: &str| {
            let n = body.len();
            format!(
                "HTTP/1.1 {code}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {n}\r\n\r\n{body}"
            )
        };
        let cases = [
            (
                r#"{"version":"unknown"}"#,
                "200 OK",
                r#"{"displayVersion":"1.4"}"#,
                "1.4",
            ),
            ("", "503 Service Unavailable", r#"{"version":"1.5"}"#, "1.5"),
        ];
        for (b1, c1, b2, want) in cases {
            let (a, b) = (rsp(c1, b1), rsp("200 OK", b2));
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let u = format!("http://{}", l.local_addr().unwrap());
            let h = std::thread::spawn(move || {
                [a, b].map(|r| {
                    let (mut s, mut buf) = (l.accept().unwrap().0, [0u8; 512]);
                    let n = s.read(&mut buf).unwrap_or(0);
                    s.write_all(r.as_bytes()).unwrap();
                    let raw = String::from_utf8_lossy(&buf[..n]);
                    raw.lines().next().unwrap_or("").to_owned()
                })
            });
            let got = fetch_server_version(&proxy_client(u)).unwrap();
            assert_eq!(got.as_deref(), Some(want));
            let p = h.join().unwrap();
            assert!(p[0].contains("/api/status") && p[1].contains("/api/health"));
        }
    }
}

#[cfg(test)]
#[path = "live_rest_tests.rs"]
mod snapshot_tests;
