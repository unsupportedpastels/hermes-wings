//! Live session-action helpers mounted inside `session_actions.rs`:
//! - `#6`: `move_session_to_project_live` with older-backend `move_session_workspace` fallback
//!   guarded strictly on missing/rejected `project_membership`.
//! - `M-18`: `reload_session_live` (multi-window safe via `focus_view_guard` / `restore_view_guard`).
//! - `M-19`: Portal-routed profile/machine menu actions (`Edit SOUL.md…`, `Remote override`).
//! - `M-20`: Header `View` menu command sync & dispatch (`Terminal`, gated `Layout editor` / `HUD`).

use std::fmt::Write as _;
use std::hash::{BuildHasher, RandomState};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::pin_sync_glue;
use gpui::{App, BorrowAppContext, Window};
use serde_json::Value;
use wings_i18n::generated::strings as s;
use wings_protocol::http_proxy::{HttpProxyClient, ProxyRequest};
use wings_shell::model::{CommandItem, ToastTone as Tone};
use wings_shell::tab_bar::{CMD_VIEW_HUD, CMD_VIEW_LAYOUT_EDITOR, CMD_VIEW_TERMINAL};
use wings_sidebar::model::{
    ProfileMenuAction, ProfileMenuKind, SessionMenuOwner, SidebarAction as SA,
};

use super::C;
use super::archive_undo;
use super::project_crud::open_terminal_glue;
use crate::export_unopened_glue::resolve_session_owner;
use crate::globals::ProtocolClientGlobal as ClientGlobal;
use crate::live_client::helpers::{
    focus_displayed_view_guard, focus_view_guard, restore_view_guard,
};
use crate::live_project_rows::subagent_delegate_sync::sanitize_session_id;
use crate::live_rest::{SessionMutationError, percent_encode};
use crate::runtime::sanitize_error_message;
use crate::workspace::WingsWorkspace;
use crate::workspace::draft_store::displayed_view_id;
use crate::workspace_mutations::norm_profile;

#[path = "session_filing.rs"]
mod filing;
pub(crate) use filing::{Move, file_session};

static MOVE_REQ_SEQ: AtomicU64 = AtomicU64::new(1);

/// Outcome of `PATCH /api/sessions/<id>` with `project_membership`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MovePatchOutcome {
    /// Backend confirmed `project_id` or `project_membership` in the `2xx` body.
    Updated,
    /// Backend returned `2xx` without `project_id` or `project_membership`.
    UpdatedWithoutMembership,
    /// Backend lacks or explicitly rejects the `project_membership` field/endpoint.
    Unsupported(String),
}

fn next_move_request_id() -> String {
    let (seq, pid) = (
        MOVE_REQ_SEQ.fetch_add(1, Ordering::Relaxed),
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
        pid.rotate_left(11),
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

pub(super) fn is_missing_rest_endpoint(status: u16, body: &[u8]) -> bool {
    if matches!(status, 405 | 501) {
        return true;
    }
    if status != 404 {
        return false;
    }
    let lower = String::from_utf8_lossy(body).to_ascii_lowercase();
    lower.contains("no such api endpoint")
        || lower.contains("endpoint is likely missing")
        || lower.contains("headless backend")
}

const MEMBERSHIP_FIELDS: &[&str] = &["project_membership", "project_id"];
const UNRELATED_PATCH_FIELDS: &[&str] = &[
    "request_id",
    "expected_revision",
    "expected_generation",
    "profile",
    "session_id",
];
const UNSUPPORTED_MARKERS: &[&str] = &[
    "invalid_params",
    "extra_forbidden",
    "unknown field",
    "unexpected field",
    "unrecognized field",
];
const NOISE_WORDS: &str = "field fields parameter params param input inputs extra unknown unexpected unrecognized forbidden invalid is are not permitted allowed supported in body the a an for of at on to with type msg loc error detail message unsupported";

fn is_noise_word(tok: &str) -> bool {
    NOISE_WORDS.split(' ').any(|w| w == tok)
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn has_ident(text: &str, needle: &str) -> bool {
    let bytes = text.as_bytes();
    let mut start = 0;
    while let Some(rel) = text[start..].find(needle) {
        let idx = start + rel;
        let end = idx + needle.len();
        let left_ok = idx == 0 || !is_ident_byte(bytes[idx - 1]);
        let right_ok = end == bytes.len() || !is_ident_byte(bytes[end]);
        if left_ok && right_ok {
            return true;
        }
        start = end;
    }
    false
}

fn loc_field(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => {
            let t = s.trim().to_ascii_lowercase();
            (!t.is_empty()).then_some(t)
        }
        Value::Array(items) => items
            .iter()
            .filter_map(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .find(|s| {
                !s.is_empty()
                    && !matches!(s.as_str(), "body" | "query" | "path" | "header" | "cookie")
            }),
        _ => None,
    }
}

fn has_unrelated_field_in_obj(obj: &serde_json::Map<String, Value>) -> bool {
    for key in ["field", "param", "loc"] {
        if let Some(name) = obj.get(key).and_then(loc_field)
            && !MEMBERSHIP_FIELDS.contains(&name.as_str())
        {
            return true;
        }
    }
    if let Some(Value::Array(fields)) = obj.get("fields")
        && fields
            .iter()
            .filter_map(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .any(|f| !f.is_empty() && !MEMBERSHIP_FIELDS.contains(&f.as_str()))
    {
        return true;
    }
    false
}

fn has_unrelated_token(text: &str) -> bool {
    if UNRELATED_PATCH_FIELDS.iter().any(|f| has_ident(text, f)) {
        return true;
    }
    let bad_tok = |tok: &str| {
        !tok.is_empty()
            && !MEMBERSHIP_FIELDS.contains(&tok)
            && !is_noise_word(tok)
            && !UNSUPPORTED_MARKERS.contains(&tok)
    };
    for quote in ['\'', '"', '`'] {
        let mut parts = text.split(quote);
        let _ = parts.next();
        while let Some(quoted) = parts.next() {
            if parts.next().is_none() {
                break;
            }
            let t = quoted.trim();
            if t.bytes().all(is_ident_byte) && bad_tok(t) {
                return true;
            }
        }
    }
    for marker in UNSUPPORTED_MARKERS {
        let mut start = 0;
        while let Some(rel) = text[start..].find(marker) {
            let before = text[..start + rel].trim_end();
            if let Some(prefix) = before.strip_suffix(':')
                && let Some(tok) = prefix
                    .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                    .next_back()
                && bad_tok(tok)
            {
                return true;
            }
            let after_idx = start + rel + marker.len();
            let tail = text[after_idx..]
                .split(['.', ';', '\n'])
                .next()
                .unwrap_or_default();
            if tail
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .any(bad_tok)
            {
                return true;
            }
            start = after_idx;
        }
    }
    false
}

fn is_unsupported_membership_text(text: &str) -> bool {
    if text.contains("invalid_project") || has_unrelated_token(text) {
        return false;
    }
    let has_marker = UNSUPPORTED_MARKERS.iter().any(|m| text.contains(m));
    let has_membership = MEMBERSHIP_FIELDS.iter().any(|f| has_ident(text, f));
    if has_marker {
        return true;
    }
    has_membership && (text.contains("not supported") || text.contains("unsupported"))
}

fn collect_obj_text(obj: &serde_json::Map<String, Value>) -> String {
    let mut out = String::new();
    for key in ["error", "code", "type", "detail", "message", "msg"] {
        if let Some(s) = obj.get(key).and_then(Value::as_str) {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(&s.to_ascii_lowercase());
        }
    }
    out
}

pub(super) fn is_unsupported_membership_body(body: &[u8]) -> bool {
    let lower = String::from_utf8_lossy(body).to_ascii_lowercase();
    if lower.contains("invalid_project") {
        return false;
    }
    if let Ok(Value::Object(obj)) = serde_json::from_slice::<Value>(body) {
        if has_unrelated_field_in_obj(&obj) {
            return false;
        }
        if let Some(Value::Array(items)) = obj.get("detail") {
            if items.is_empty() {
                return false;
            }
            let mut saw_unsupported = false;
            for item in items {
                let Some(io) = item.as_object() else {
                    return false;
                };
                if has_unrelated_field_in_obj(io) {
                    return false;
                }
                let text = collect_obj_text(io);
                if has_unrelated_token(&text) || text.contains("invalid_project") {
                    return false;
                }
                if UNSUPPORTED_MARKERS.iter().any(|m| text.contains(m))
                    || text.contains("extra inputs are not permitted")
                {
                    saw_unsupported = true;
                } else {
                    return false;
                }
            }
            return saw_unsupported;
        }
        let text = collect_obj_text(&obj);
        if text.is_empty() {
            return false;
        }
        return is_unsupported_membership_text(&text);
    }
    is_unsupported_membership_text(&lower)
}

pub(super) fn classify_patch_response(
    status: u16,
    body: &[u8],
) -> Result<MovePatchOutcome, SessionMutationError> {
    use SessionMutationError::{Conflict, Failed};
    if (200..=299).contains(&status) {
        let has_membership = serde_json::from_slice::<Value>(body)
            .ok()
            .and_then(|v| {
                v.as_object()
                    .map(|o| o.contains_key("project_id") || o.contains_key("project_membership"))
            })
            .unwrap_or(false);
        return Ok(if has_membership {
            MovePatchOutcome::Updated
        } else {
            MovePatchOutcome::UpdatedWithoutMembership
        });
    }
    let msg = format!("project move returned HTTP {status}");
    match status {
        409 => Err(Conflict),
        405 | 501 => Ok(MovePatchOutcome::Unsupported(msg)),
        404 if is_missing_rest_endpoint(404, body) => Ok(MovePatchOutcome::Unsupported(msg)),
        404 => Err(Failed("Session no longer exists".into())),
        400 | 422 if is_unsupported_membership_body(body) => Ok(MovePatchOutcome::Unsupported(msg)),
        _ => Err(Failed(msg)),
    }
}

fn parse_snapshot(body: &[u8]) -> Result<(u64, Option<u64>), SessionMutationError> {
    use SessionMutationError::Failed;
    let bad = || Failed("invalid mutation snapshot JSON".into());
    let val: Value = serde_json::from_slice(body).map_err(|_| bad())?;
    let obj = val.as_object().ok_or_else(bad)?;
    if obj.get("exists").and_then(Value::as_bool) == Some(false) {
        return Err(Failed("Session no longer exists".into()));
    }
    let non_null = |k: &str| obj.get(k).filter(|v| !v.is_null());
    let rev = ["runtime_revision", "revision", "expected_revision"]
        .into_iter()
        .find_map(non_null)
        .and_then(Value::as_u64)
        .ok_or_else(bad)?;
    let gen_val = obj
        .get("runtime_generation")
        .or_else(|| non_null("generation").or_else(|| non_null("expected_generation")));
    let expected_gen = match gen_val {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_u64().ok_or_else(bad)?),
    };
    Ok((rev, expected_gen))
}

pub(crate) fn patch_project_membership(
    http: &HttpProxyClient,
    profile: &str,
    sid: &str,
    membership: Value,
) -> Result<MovePatchOutcome, SessionMutationError> {
    use SessionMutationError::Failed;
    let trimmed = sid.trim();
    if trimmed.is_empty() || matches!(trimmed, "." | "..") {
        return Err(Failed("Invalid session ID".into()));
    }
    let encoded_id = percent_encode(sid);
    let secret = &http.connection().token;
    let prof = profile.trim();
    let snap_req = ProxyRequest {
        method: "GET".into(),
        path: format!("/api/sessions/{encoded_id}/mutation-snapshot"),
        query: (!prof.is_empty()).then(|| format!("profile={}", percent_encode(prof))),
        ..Default::default()
    };
    let snap_resp = http
        .forward(&snap_req)
        .map_err(|e| Failed(sanitize_error_message(&e.to_string(), &[secret.as_str()])))?;
    if is_missing_rest_endpoint(snap_resp.status, &snap_resp.body) {
        return Ok(MovePatchOutcome::Unsupported(format!(
            "mutation snapshot returned HTTP {}",
            snap_resp.status
        )));
    }
    if snap_resp.status == 404 {
        return Err(Failed("Session no longer exists".into()));
    }
    if !(200..=299).contains(&snap_resp.status) {
        return Err(Failed(format!(
            "mutation snapshot returned HTTP {}",
            snap_resp.status
        )));
    }
    let (expected_revision, expected_generation) = parse_snapshot(&snap_resp.body)?;
    let mut payload = serde_json::Map::from_iter([
        ("request_id".into(), Value::String(next_move_request_id())),
        ("expected_revision".into(), expected_revision.into()),
        ("project_membership".into(), membership),
    ]);
    if !prof.is_empty() {
        payload.insert("profile".into(), Value::String(prof.to_owned()));
    }
    if let Some(g) = expected_generation {
        payload.insert("expected_generation".into(), g.into());
    }
    let body = serde_json::to_vec(&Value::Object(payload))
        .map_err(|_| Failed("failed to encode project move payload".into()))?;
    let patch_req = ProxyRequest {
        method: "PATCH".into(),
        path: format!("/api/sessions/{encoded_id}"),
        content_type: Some("application/json".into()),
        body,
        ..Default::default()
    };
    let patch_resp = http
        .forward(&patch_req)
        .map_err(|e| Failed(sanitize_error_message(&e.to_string(), &[secret.as_str()])))?;
    classify_patch_response(patch_resp.status, &patch_resp.body)
}

const SWITCH_MACHINE_TO_RELOAD: &str = "Open this chat before reloading it.";

pub(crate) fn set_session_archived_for(
    ws: &mut WingsWorkspace,
    p: String,
    sid: String,
    archived: bool,
    cx: &mut C<'_>,
) {
    ws.dismiss_sidebar_menus();
    if matches!(sid.trim(), "" | "." | "..") {
        return cx.notify();
    }
    let gen_id = ws.live.connection_generation;
    if !ws.is_live_mode() {
        if archived && let Some(snap) = archive_undo::take_fixture_session(ws, &sid) {
            let entry = archive_undo::ArchiveUndoEntry::fixture(sid, p, gen_id, snap);
            return archive_undo::record_and_attach(ws, entry, cx);
        }
        return cx.notify();
    }
    let (a, u) = (s::DESKTOP_ARCHIVE_FAILED, s::DESKTOP_UNARCHIVE_FAILED);
    let (fail, verb) = if archived {
        (a, "archive")
    } else {
        (u, "restore")
    };
    let far = wings_protocol::remote_owner::is_remote(&p);
    if !far && !ws.is_live_online(cx) {
        let m = Some(format!("Connect to a gateway to {verb} this chat."));
        return ws.toast(fail, m, Tone::Warning, cx);
    }
    let Some(http) = crate::remote_chats::client_of(ws, &p) else {
        let m = if far {
            s::NOTIFICATIONS_ERRORS_GATEWAY_NOT_CONNECTED.into()
        } else {
            "Gateway HTTP client is not ready.".into()
        };
        return ws.toast(fail, Some(m), Tone::Warning, cx);
    };
    let started = archive_undo::mutation_seq();
    let pin_edits =
        (archived && !far).then(|| pin_sync_glue::capture_archive_pin_edits(ws, &p, &sid, cx));
    let rx = archive_undo::spawn_archive_request(http, p.clone(), sid.clone(), archived);
    cx.spawn(async move |weak, cx| {
        let res = archive_undo::recv_archive_result(rx, archived).await;
        if res.is_ok()
            && let Some(edits) = pin_edits.as_ref()
        {
            cx.update(|cx: &mut App| pin_sync_glue::cleanup_pin_intents_for_archive(edits, cx));
        }
        let _ = weak.update(cx, |ws, cx| match res {
            _ if ws.live.connection_generation != gen_id
                || !ws.is_live_mode()
                || archive_undo::was_deleted_since(cx.entity_id(), gen_id, &p, &sid, started) => {}
            Ok(()) if archived => {
                ws.remove_live_session_from_view(&p, &sid, cx);
                let entry = archive_undo::ArchiveUndoEntry::live(sid, p, gen_id);
                archive_undo::record_and_attach(ws, entry, cx);
            }
            Ok(()) => {
                for tid in archive_undo::remove_session(cx.entity_id(), &p, &sid) {
                    archive_undo::dismiss_undo_toast(ws, &tid, cx);
                }
                archive_undo::refresh_restored_live_session(ws, &p, cx);
                ws.toast(s::DESKTOP_RESTORED, None, Tone::Success, cx);
            }
            Err(e) => {
                let msg = archive_undo::archive_error_text(ws, &e, cx);
                ws.toast(fail, msg, Tone::Warning, cx);
            }
        });
    })
    .detach();
    cx.notify();
}

pub(crate) fn sync_displayed_view_after(
    ws: &mut WingsWorkspace,
    displayed: Option<u64>,
    w: &mut Window,
    cx: &mut C<'_>,
) {
    let saved = if ws.is_live_mode() && cx.has_global::<ClientGlobal>() {
        cx.update_global::<ClientGlobal, _>(|g, _| focus_displayed_view_guard(&mut g.0, displayed))
            .and_then(|(_, prev)| prev)
    } else {
        None
    };
    ws.sync_live_after(w, cx);
    if saved.is_some() && cx.has_global::<ClientGlobal>() {
        cx.update_global::<ClientGlobal, _>(|g, _| restore_view_guard(&mut g.0, saved));
    }
}

/// Reloads an open session's transcript (preserving another window's focused tab) or
/// refreshes the owning profile's session list when the session is unopened (`M-18`).
pub(crate) fn reload_session(
    ws: &mut WingsWorkspace,
    sid: String,
    owner: Option<SessionMenuOwner>,
    w: &mut Window,
    cx: &mut C<'_>,
) {
    ws.dismiss_sidebar_menus();
    let Some(clean) = sanitize_session_id(&sid).map(str::to_owned) else {
        return cx.notify();
    };
    if !ws.is_live_mode() {
        if let Ok(resolved) = resolve_session_owner(ws, &clean, owner.as_ref(), cx)
            && resolved.is_same_connection(&ws.workspace.connection_id)
            && norm_profile(&ws.workspace.active_profile) == resolved.profile
            && ws.workspace.active_session_id.as_deref() == Some(clean.as_str())
        {
            ws.workspace
                .select_session(Some(&clean), Some(&mut ws.shell));
        }
        return cx.notify();
    }
    if !ws.is_live_online(cx) {
        let m = Some(s::NOTIFICATIONS_ERRORS_GATEWAY_NOT_CONNECTED.into());
        return ws.toast(s::ZONES_RELOAD, m, Tone::Warning, cx);
    }
    let resolved = match resolve_session_owner(ws, &clean, owner.as_ref(), cx) {
        Ok(r) => r,
        Err(msg) => return ws.toast(s::ZONES_RELOAD, Some(msg.into()), Tone::Warning, cx),
    };
    if !resolved.is_same_connection(&ws.workspace.connection_id) {
        let m = Some(SWITCH_MACHINE_TO_RELOAD.into());
        return ws.toast(s::ZONES_RELOAD, m, Tone::Warning, cx);
    }
    let want_prof = norm_profile(&resolved.profile).to_owned();
    let orig_prof = norm_profile(&ws.workspace.active_profile).to_owned();
    let orig_displayed = ws
        .live
        .last_timeline_rev
        .map(|(v, _, _)| v)
        .or_else(|| displayed_view_id(ws));
    let target_view = cx.try_global::<ClientGlobal>().and_then(|g| {
        g.0.tabs
            .iter()
            .find(|t| norm_profile(&t.profile) == want_prof && t.owns_session(&clean))
            .map(|t| t.view_id)
    });
    if let Some(view_id) = target_view
        && cx.has_global::<ClientGlobal>()
    {
        let refreshed = cx.update_global::<ClientGlobal, _>(|g, _| {
            let Some((_, prev)) = focus_view_guard(&mut g.0, view_id) else {
                return false;
            };
            g.0.refresh_chat();
            restore_view_guard(&mut g.0, prev);
            true
        });
        if refreshed {
            let matches_active = orig_displayed == Some(view_id)
                || (orig_displayed.is_none()
                    && orig_prof == want_prof
                    && ws.workspace.active_session_id.as_deref() == Some(clean.as_str()));
            if matches_active {
                (ws.live.last_timeline_rev, ws.live.last_projection_key) = (None, None);
            }
            sync_displayed_view_after(ws, orig_displayed, w, cx);
            return;
        }
    }
    let saved = cx
        .has_global::<ClientGlobal>()
        .then(|| {
            cx.update_global::<ClientGlobal, _>(|g, _| {
                focus_displayed_view_guard(&mut g.0, orig_displayed)
            })
            .and_then(|(_, prev)| prev)
        })
        .flatten();
    archive_undo::refresh_restored_live_session(ws, &want_prof, cx);
    if saved.is_some() && cx.has_global::<ClientGlobal>() {
        cx.update_global::<ClientGlobal, _>(|g, _| restore_view_guard(&mut g.0, saved));
    }
    ws.refresh_profile_sidecars(&want_prof, w, cx);
    cx.notify();
}

/// Builds the Portal route for `M-19` profile/machine menu actions.
pub(super) fn profile_menu_route(action: &ProfileMenuAction, active_profile: &str) -> String {
    let profile = action
        .profile
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| norm_profile(active_profile));
    let conn = action
        .connection_id
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty());
    let mut params = Vec::new();
    match &action.kind {
        ProfileMenuKind::RemoteOverride => {
            params.push("tab=gateway".into());
            if let Some(cid) = conn {
                params.push(format!("connection={}", percent_encode(cid)));
            }
        }
        kind => {
            params.push(format!("agentProfile={}", percent_encode(profile)));
            if let Some(cid) = conn {
                params.push(format!("connection={}", percent_encode(cid)));
            }
            let tab = match kind {
                ProfileMenuKind::EditSoul => Some("instructions"),
                ProfileMenuKind::EditAgent => Some("name"),
                _ => None,
            };
            if let Some(tab) = tab {
                params.push("panel=settings".into());
                params.push(format!("tab=agent%3A{tab}"));
            }
        }
    }
    format!("/settings?{}", params.join("&"))
}

pub(super) fn handle_profile_menu(
    ws: &mut WingsWorkspace,
    action: ProfileMenuAction,
    w: &mut Window,
    cx: &mut C<'_>,
) {
    ws.dismiss_sidebar_menus();
    let route = profile_menu_route(&action, &ws.workspace.active_profile);
    ws.open_settings_route(&route, w, cx);
}

fn usable_terminal_session(ws: &WingsWorkspace) -> Option<String> {
    ws.workspace
        .active_session_id
        .as_deref()
        .and_then(sanitize_session_id)
        .filter(|id| !id.starts_with("__new__"))
        .map(str::to_owned)
}

pub(super) fn sync_view_menu_commands_with(
    ws: &mut WingsWorkspace,
    connected: bool,
    can_open: impl FnOnce(&WingsWorkspace, &str) -> bool,
) {
    ws.shell.commands.retain(|c| {
        !matches!(
            c.id.as_str(),
            CMD_VIEW_TERMINAL | CMD_VIEW_LAYOUT_EDITOR | CMD_VIEW_HUD
        )
    });
    if connected
        && let Some(sid) = usable_terminal_session(ws)
        && open_terminal_glue::is_local_connection(ws)
        && can_open(ws, &sid)
    {
        ws.shell
            .commands
            .push(CommandItem::new(CMD_VIEW_TERMINAL, s::SIDEBAR_TERMINAL));
    }
}

/// Registers capability-gated `M-20` View menu commands into `shell.commands`.
pub(super) fn sync_view_menu_commands(ws: &mut WingsWorkspace, connected: bool) {
    sync_view_menu_commands_with(ws, connected, |w, sid| {
        open_terminal_glue::can_open_in_terminal(w, Some(sid))
    });
}

/// Dispatches `M-20` View menu commands (`Terminal`, gated `Layout editor` / `HUD`).
pub(super) fn handle_view_menu_command(
    ws: &mut WingsWorkspace,
    cmd_id: &str,
    w: &mut Window,
    cx: &mut C<'_>,
) -> bool {
    match cmd_id {
        CMD_VIEW_TERMINAL => {
            ws.shell.tab_menu_open = false;
            if let Some(sid) = usable_terminal_session(ws)
                && open_terminal_glue::is_local_connection(ws)
            {
                let _ =
                    open_terminal_glue::dispatch_action(ws, &SA::OpenSessionInTerminal(sid), w, cx);
            } else {
                ws.toast(s::SIDEBAR_TERMINAL, None, Tone::Neutral, cx);
            }
            true
        }
        CMD_VIEW_LAYOUT_EDITOR => {
            ws.shell.tab_menu_open = false;
            ws.toast(s::TITLEBAR_LAYOUT_EDITOR, None, Tone::Neutral, cx);
            true
        }
        CMD_VIEW_HUD => {
            ws.shell.tab_menu_open = false;
            ws.toast(s::TITLEBAR_ENTER_HUD, None, Tone::Neutral, cx);
            true
        }
        _ => false,
    }
}

#[cfg(test)]
#[path = "session_move_fallback_fix_tests.rs"]
mod fix_tests;
#[cfg(test)]
#[path = "session_move_fallback_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "sidebar_wire_tests.rs"]
pub(crate) mod wire;
