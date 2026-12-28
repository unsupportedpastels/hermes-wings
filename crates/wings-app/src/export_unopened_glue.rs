//! Off-thread paginated Markdown export for unopened/uncached live sessions (`H-07`).
//!
//! Uses [`wings_protocol::http_proxy::HttpProxyClient`] (single transport boundary)
//! and tracks in-flight claims at app scope so origin-window closure always clears
//! shared state and never strands a session's export action.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use wings_ui::scale::design;

use gpui::{App, BorrowAppContext, Context, EntityId, Global, Pixels, Point, Window, WindowId};
use serde_json::Value;
use wings_i18n::generated::strings as s;
use wings_protocol::credentials::os_keychain_denied;
use wings_protocol::http_proxy::{HttpProxyClient, ProxyError, ProxyRequest, ProxyResponse};
use wings_protocol::sidebar_model::{normalize_pin_connection_id, session_owner_connection};
use wings_shell::model::ToastTone as Tone;
use wings_sidebar::model::{ChatRowModel, SessionMenuOwner, SidebarAction as SA};
use wings_sidebar::owner_collisions;
use wings_transcript::model::{MessageRole, TranscriptMessage};
use wings_webview::guards::real_web_view_denied;

use crate::globals::ProtocolClientGlobal as ClientGlobal;
use crate::live_rest::percent_encode;
use crate::runtime::sanitize_error_message;
use crate::tab_menu_glue::BranchTarget;
use crate::workspace::WingsWorkspace;
use crate::workspace_actions::session_actions::{
    archive_undo, export_transcript_markdown, project_crud,
};
use crate::workspace_mutations::norm_profile;

pub(crate) const AMBIGUOUS_SESSION_OWNER: &str =
    "Multiple agents share this chat ID. Open the chat first.";

#[derive(Clone)]
struct RecordedMenuOwner {
    window_id: WindowId,
    generation: u64,
    session_id: String,
    anchor_bits: (u32, u32),
    owner: Option<SessionMenuOwner>,
    branch: Option<BranchTarget>,
}

#[derive(Default)]
struct ContextMenuOwners {
    by_entity: HashMap<EntityId, RecordedMenuOwner>,
}

impl Global for ContextMenuOwners {}

fn anchor_bits(anchor: Point<Pixels>) -> (u32, u32) {
    let clean = |v: Pixels| {
        let f = design(v);
        if f.is_finite() { f } else { 0.0 }.to_bits()
    };
    (clean(anchor.x), clean(anchor.y))
}

fn record_menu_owner(record: RecordedMenuOwner, cx: &mut Context<WingsWorkspace>) {
    let entity = cx.entity_id();
    let live: HashSet<WindowId> = cx.windows().into_iter().map(|h| h.window_id()).collect();
    cx.update_default_global::<ContextMenuOwners, _>(|state, _| {
        state.by_entity.retain(|_, r| live.contains(&r.window_id));
        state.by_entity.insert(entity, record);
    });
}

/// A full menu action must still belong to this window's original connection and row.
pub(crate) fn mutation_menu_owner(
    ws: &WingsWorkspace,
    cx: &Context<WingsWorkspace>,
) -> Option<SessionMenuOwner> {
    let menu = ws.workspace.sidebar.context_menu.as_ref()?;
    let record = cx
        .try_global::<ContextMenuOwners>()?
        .by_entity
        .get(&cx.entity_id())?;
    (record.generation == ws.live.connection_generation
        && record.session_id == menu.session_id
        && record.anchor_bits == anchor_bits(menu.anchor))
    .then(|| record.owner.clone().unwrap_or_default())
}

pub(crate) fn clear_menu_owner(cx: &mut Context<WingsWorkspace>) {
    let entity = cx.entity_id();
    if cx.has_global::<ContextMenuOwners>() {
        cx.update_default_global::<ContextMenuOwners, _>(|state, _| {
            state.by_entity.remove(&entity);
        });
    }
}

pub(crate) fn take_menu_owner(
    ws: &WingsWorkspace,
    session_id: &str,
    cx: &mut Context<WingsWorkspace>,
) -> Option<SessionMenuOwner> {
    take_record(ws, session_id, cx)?.owner
}

pub(crate) fn take_branch(
    ws: &WingsWorkspace,
    id: &str,
    cx: &mut Context<WingsWorkspace>,
) -> Option<BranchTarget> {
    let target = take_record(ws, id, cx)?.branch?;
    target.still_matches(ws).then_some(target)
}

fn take_record(
    ws: &WingsWorkspace,
    session_id: &str,
    cx: &mut Context<WingsWorkspace>,
) -> Option<RecordedMenuOwner> {
    let entity = cx.entity_id();
    let recorded = cx.has_global::<ContextMenuOwners>().then(|| {
        cx.update_default_global::<ContextMenuOwners, _>(|state, _| state.by_entity.remove(&entity))
    })??;
    let menu = ws.workspace.sidebar.context_menu.as_ref()?;
    let same = menu.session_id == session_id
        && recorded.session_id == session_id
        && anchor_bits(menu.anchor) == recorded.anchor_bits;
    same.then_some(recorded)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedSessionOwner {
    pub(crate) profile: String,
    pub(crate) connection_id: Option<String>,
}

impl ResolvedSessionOwner {
    pub(crate) fn effective_connection<'a>(&'a self, ws_conn: &'a str) -> &'a str {
        normalize_pin_connection_id(Some(self.connection_id.as_deref().unwrap_or(ws_conn)))
    }

    pub(crate) fn is_same_connection(&self, ws_conn: &str) -> bool {
        self.effective_connection(ws_conn) == normalize_pin_connection_id(Some(ws_conn))
    }
}

fn trim_non_empty(v: Option<&str>) -> Option<&str> {
    v.map(str::trim).filter(|s| !s.is_empty())
}

fn row_matches_sid(r: &ChatRowModel, sid: &str) -> bool {
    r.id == sid || r.matches_stored_id(sid)
}

pub(crate) fn for_each_sidebar_row_with_fallback<'a>(
    ws: &'a WingsWorkspace,
    visit: impl FnMut(&'a ChatRowModel, &'a str),
) {
    let active = norm_profile(&ws.workspace.active_profile);
    owner_collisions::visit_loaded(&ws.workspace.sidebar, active, visit);
}

/// Resolves the unique `(profile, connection_id)` owner for `sid`, rejecting ambiguous
/// cross-profile or cross-connection matches when `explicit` does not disambiguate.
pub(crate) fn resolve_session_owner(
    ws: &WingsWorkspace,
    sid: &str,
    explicit: Option<&SessionMenuOwner>,
    cx: &Context<WingsWorkspace>,
) -> Result<ResolvedSessionOwner, &'static str> {
    let ws_conn = normalize_pin_connection_id(Some(&ws.workspace.connection_id));
    let active = norm_profile(&ws.workspace.active_profile);
    let req_prof = explicit
        .and_then(|o| trim_non_empty(o.profile.as_deref()))
        .map(norm_profile);
    let req_conn = explicit
        .and_then(|o| trim_non_empty(o.connection_id.as_deref()))
        .map(|c| normalize_pin_connection_id(Some(c)));
    let mut owners: BTreeSet<(String, String)> = BTreeSet::new();
    for_each_sidebar_row_with_fallback(ws, |r, fb| {
        if row_matches_sid(r, sid) {
            let conn = session_owner_connection(r.connection_id.as_deref(), Some(ws_conn));
            if req_conn.is_none_or(|want| conn == want) {
                let prof = norm_profile(trim_non_empty(r.profile.as_deref()).unwrap_or(fb));
                owners.insert((prof.to_owned(), conn.to_owned()));
            }
        }
    });
    if req_conn.is_none_or(|want| want == ws_conn)
        && let Some(g) = cx.try_global::<ClientGlobal>()
    {
        for t in g.0.tabs.iter().filter(|t| t.owns_session(sid)) {
            owners.insert((norm_profile(&t.profile).to_owned(), ws_conn.to_owned()));
        }
    }
    let ext_conn = |conn: &str| (conn != ws_conn).then(|| conn.to_owned());
    if let Some(prof) = req_prof {
        if let Some(conn) = req_conn {
            return Ok(ResolvedSessionOwner {
                profile: prof.to_owned(),
                connection_id: ext_conn(conn),
            });
        }
        let matching: Vec<&str> = owners
            .iter()
            .filter(|(p, _)| p == prof)
            .map(|(_, c)| c.as_str())
            .collect();
        return match matching.as_slice() {
            [] => Ok(ResolvedSessionOwner {
                profile: prof.to_owned(),
                connection_id: None,
            }),
            [conn] => Ok(ResolvedSessionOwner {
                profile: prof.to_owned(),
                connection_id: ext_conn(conn),
            }),
            _ => Err(AMBIGUOUS_SESSION_OWNER),
        };
    }
    match owners.len() {
        0 => Ok(ResolvedSessionOwner {
            profile: active.to_owned(),
            connection_id: req_conn.and_then(ext_conn),
        }),
        1 => {
            let (profile, conn) = owners.into_iter().next().unwrap_or_default();
            Ok(ResolvedSessionOwner {
                profile,
                connection_id: ext_conn(&conn),
            })
        }
        _ => Err(AMBIGUOUS_SESSION_OWNER),
    }
}

pub(crate) fn session_title_for_owner(
    ws: &WingsWorkspace,
    sid: &str,
    owner: &ResolvedSessionOwner,
) -> String {
    let ws_conn = normalize_pin_connection_id(Some(&ws.workspace.connection_id));
    let want_conn = owner.effective_connection(ws_conn);
    if want_conn == ws_conn
        && let Some(rec) = ws
            .workspace
            .sessions
            .get(sid)
            .filter(|r| norm_profile(&r.profile) == owner.profile)
    {
        return rec.title.clone();
    }
    let mut found = String::new();
    for_each_sidebar_row_with_fallback(ws, |r, fb| {
        if !found.is_empty() || !row_matches_sid(r, sid) {
            return;
        }
        let conn = session_owner_connection(r.connection_id.as_deref(), Some(ws_conn));
        let prof = norm_profile(trim_non_empty(r.profile.as_deref()).unwrap_or(fb));
        if conn == want_conn && prof == owner.profile && !r.title.trim().is_empty() {
            found.clone_from(&r.title);
        }
    });
    found
}

pub(crate) fn dispatch_context_menu_action(
    ws: &mut WingsWorkspace,
    session_id: String,
    pinned: bool,
    anchor: Point<Pixels>,
    owner: Option<SessionMenuOwner>,
    w: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    clear_menu_owner(cx);
    if owner.is_some() {
        ws.group_chats.sidebar.dismiss_menu();
    }
    let agent = crate::chat_search::owner_of(ws, &session_id);
    let already = match ws.is_live_mode() {
        true => crate::remote_tabs::is_open(&agent, &session_id, cx),
        false => ws.shell.tabs.iter().any(|t| t.id == session_id),
    };
    let open = SA::OpenContextMenu {
        session_id,
        pinned,
        anchor,
    };
    let _ = project_crud::dispatch_action(ws, &open, w, cx);
    if ws.workspace.sidebar.apply(open) {
        cx.notify();
    }
    if owner_collisions::menu_owner_changed(&ws.workspace.sidebar, owner.as_ref()) {
        ws.workspace.sidebar.dismiss_context_menu();
        return cx.notify();
    }
    if let Some(menu) = &ws.workspace.sidebar.context_menu {
        let record = RecordedMenuOwner {
            window_id: w.window_handle().window_id(),
            generation: ws.live.connection_generation,
            session_id: menu.session_id.clone(),
            anchor_bits: anchor_bits(menu.anchor),
            branch: BranchTarget::sidebar(ws, &menu.session_id, owner.as_ref(), cx),
            owner: owner.filter(|o| !o.is_empty()),
        };
        record_menu_owner(record, cx);
    }
    ws.workspace.sidebar.menu_chat_open = already;
}

pub(crate) fn export_session_owned(
    ws: &mut WingsWorkspace,
    sid: String,
    owner: Option<SessionMenuOwner>,
    cx: &mut Context<WingsWorkspace>,
) {
    ws.dismiss_sidebar_menus();
    let clean = sid.trim();
    if clean.is_empty() {
        return cx.notify();
    }
    let owner = owner.filter(|o| !o.is_empty());
    let resolved = match resolve_session_owner(ws, clean, owner.as_ref(), cx) {
        Ok(r) => r,
        Err(m) => {
            return ws.toast(
                s::DESKTOP_SESSION_EXPORT_FAILED,
                Some(m.into()),
                Tone::Warning,
                cx,
            );
        }
    };
    let same = resolved.is_same_connection(&ws.workspace.connection_id);
    let title = if owner.is_some() {
        session_title_for_owner(ws, clean, &resolved)
    } else {
        ws.session_title_for(clean)
    };
    let loaded = &ws.workspace;
    let active_match = same
        && norm_profile(&loaded.active_profile) == resolved.profile
        && loaded.active_session_id.as_deref() == Some(sid.as_str());
    let unconfirmed = cx
        .try_global::<crate::globals::ProtocolClientGlobal>()
        .is_some_and(|g| g.0.history.is_unconfirmed());
    let (h, msgs) = if active_match && (loaded.transcript.has_older || unconfirmed) {
        // Only the newest or unconfirmed messages are loaded: export what the gateway has.
        return export_unopened_session(ws, sid, title, owner, cx);
    } else if active_match {
        let h = if title.is_empty() {
            &loaded.transcript.session_title
        } else {
            &title
        };
        (h.as_str(), loaded.transcript.messages.as_slice())
    } else if let Some(r) = loaded
        .sessions
        .get(&sid)
        .filter(|r| same && norm_profile(&r.profile) == resolved.profile)
    {
        (r.title.as_str(), r.messages.as_slice())
    } else {
        return export_unopened_session(ws, sid, title, owner, cx);
    };
    let md = export_transcript_markdown(h, msgs);
    if real_web_view_denied() {
        return ws.toast(EXPORT_UNAVAILABLE, None, Tone::Neutral, cx);
    }
    ws.prompt_and_write_export(title, sid, md, cx);
}

const EXPORT_PAGE_SIZE: usize = 500;
const MAX_EXPORT_PAGES: usize = 200;
/// Matches Desktop `getAllSessionMessages` (`maxJsonChars = 32_000_000`).
pub(crate) const MAX_EXPORT_BYTES: usize = 32 * 1024 * 1024;
const EXPORT_UNAVAILABLE: &str = "Export unavailable";
const OPEN_BEFORE_EXPORT: &str = "Open this chat before exporting it.";

static NEXT_EXPORT_CLAIM_ID: AtomicU64 = AtomicU64::new(1);

type ClaimKey = (String, String, String);

#[derive(Default)]
struct ExportInFlight {
    active: HashMap<ClaimKey, u64>,
}

impl Global for ExportInFlight {}

fn make_claim_key(conn_id: &str, profile: &str, sid: &str) -> ClaimKey {
    (
        normalize_pin_connection_id(Some(conn_id)).to_owned(),
        norm_profile(profile).to_owned(),
        sid.to_owned(),
    )
}

fn begin_claim(key: ClaimKey, cx: &mut Context<WingsWorkspace>) -> Option<u64> {
    let claim_id = NEXT_EXPORT_CLAIM_ID.fetch_add(1, Ordering::Relaxed);
    cx.update_default_global::<ExportInFlight, _>(|state, _| {
        if let std::collections::hash_map::Entry::Vacant(e) = state.active.entry(key) {
            e.insert(claim_id);
            Some(claim_id)
        } else {
            None
        }
    })
}

fn release_claim(state: &mut ExportInFlight, key: &ClaimKey, claim_id: u64) {
    if state.active.get(key).copied() == Some(claim_id) {
        state.active.remove(key);
    }
}

fn end_claim(key: &ClaimKey, claim_id: u64, app: &mut App) {
    if app.has_global::<ExportInFlight>() {
        app.update_default_global::<ExportInFlight, _>(|state, _| {
            release_claim(state, key, claim_id);
        });
    }
}

#[cfg(test)]
pub(crate) fn active_claim_count(app: &App) -> usize {
    app.try_global::<ExportInFlight>()
        .map_or(0, |state| state.active.len())
}

fn validate_session_segment(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || matches!(trimmed, "." | "..") {
        return Err("Invalid session ID".into());
    }
    Ok(percent_encode(trimmed))
}

fn extract_content_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Array(parts) => {
            let mut out = String::new();
            for part in parts {
                let piece = part
                    .as_str()
                    .or_else(|| part.get("text").and_then(Value::as_str))
                    .unwrap_or_default();
                if piece.is_empty() {
                    continue;
                }
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(piece);
            }
            Some(out)
        }
        _ => None,
    }
}

/// Converts raw `/api/sessions/<id>/messages` JSON objects into exportable
/// transcript rows, skipping hidden, `model_only`, tool, and empty entries.
pub(crate) fn parse_export_messages(rows: &[Value]) -> Vec<TranscriptMessage> {
    let mut out = Vec::new();
    for row in rows {
        let Some(obj) = row.as_object() else {
            continue;
        };
        if obj.get("model_only").and_then(Value::as_bool) == Some(true)
            || obj.get("display_kind").and_then(Value::as_str) == Some("hidden")
        {
            continue;
        }
        let role = match obj.get("role").and_then(Value::as_str) {
            Some("user") => MessageRole::User,
            Some("assistant") => MessageRole::Assistant,
            Some("system") => MessageRole::System,
            _ => continue,
        };
        let content = obj
            .get("display_content")
            .and_then(extract_content_text)
            .filter(|t| !t.trim().is_empty())
            .or_else(|| obj.get("content").and_then(extract_content_text))
            .unwrap_or_default();
        if content.trim().is_empty() {
            continue;
        }
        out.push(TranscriptMessage {
            role,
            content,
            ..TranscriptMessage::default()
        });
    }
    out
}

fn is_response_too_large(err: &ProxyError) -> bool {
    matches!(err, ProxyError::InvalidResponse(msg) if *msg == "response body too large")
}

/// Fetches all pages of an unopened session via `GET /api/sessions/<id>/messages`
/// and renders them with [`export_transcript_markdown`].
pub(crate) fn fetch_unopened_export_markdown(
    http: &HttpProxyClient,
    profile: &str,
    connection_id: Option<&str>,
    sid: &str,
    initial_title: &str,
    max_bytes: usize,
) -> Result<(String, String), String> {
    let secret = http.connection().token.as_str();
    fetch_unopened_export_markdown_with(
        profile,
        connection_id,
        sid,
        initial_title,
        max_bytes,
        secret,
        |req| http.forward(req),
    )
}

pub(crate) fn fetch_unopened_export_markdown_with(
    profile: &str,
    connection_id: Option<&str>,
    sid: &str,
    initial_title: &str,
    max_bytes: usize,
    secret: &str,
    mut send: impl FnMut(&ProxyRequest) -> Result<ProxyResponse, ProxyError>,
) -> Result<(String, String), String> {
    let encoded_id = validate_session_segment(sid)?;
    let path = format!("/api/sessions/{encoded_id}/messages");
    let prof = profile.trim();
    let prof_suffix = (!prof.is_empty()).then(|| format!("&profile={}", percent_encode(prof)));
    let mut resolved_title = initial_title.trim().to_owned();
    let mut messages = Vec::new();
    let mut offset: usize = 0;
    let mut total_bytes: usize = 0;
    let mut page_limit: usize = EXPORT_PAGE_SIZE;

    for page_idx in 0..MAX_EXPORT_PAGES {
        let resp = loop {
            let mut query =
                format!("limit={page_limit}&offset={offset}&order=oldest&include_compacted=true");
            if let Some(suffix) = prof_suffix.as_deref() {
                query.push_str(suffix);
            }
            let req = ProxyRequest {
                method: "GET".into(),
                path: path.clone(),
                query: Some(query),
                connection_id: connection_id.map(str::to_owned),
                ..Default::default()
            };
            match send(&req) {
                Err(err) if is_response_too_large(&err) && page_limit > 1 => {
                    page_limit /= 2;
                }
                Err(err) if is_response_too_large(&err) => {
                    return Err("Transcript exceeds export size limit".into());
                }
                Err(err) => {
                    return Err(sanitize_error_message(&err.to_string(), &[secret]));
                }
                Ok(resp) => break resp,
            }
        };
        if resp.status == 404 {
            return Err("Session no longer exists".into());
        }
        if !(200..=299).contains(&resp.status) {
            return Err(format!("session export returned HTTP {}", resp.status));
        }
        total_bytes = total_bytes.saturating_add(resp.body.len());
        if total_bytes > max_bytes {
            return Err("Transcript exceeds export size limit".into());
        }
        let val: Value = serde_json::from_slice(&resp.body)
            .map_err(|_| "invalid session messages JSON".to_owned())?;
        let rows = val
            .get("messages")
            .and_then(Value::as_array)
            .or_else(|| val.as_array())
            .ok_or_else(|| "invalid session messages JSON".to_owned())?;
        if resolved_title.is_empty()
            && let Some(t) = val
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|t| !t.is_empty())
        {
            resolved_title = t.to_owned();
        }
        messages.extend(parse_export_messages(rows));
        let Some(pag) = val.get("pagination").and_then(Value::as_object) else {
            break;
        };
        match pag.get("has_more").and_then(Value::as_bool) {
            Some(false) => break,
            Some(true) => {
                if rows.is_empty() {
                    return Err("Session export pagination did not advance".into());
                }
            }
            None => {
                if rows.is_empty() {
                    break;
                }
                let reported_limit = pag
                    .get("limit")
                    .and_then(Value::as_u64)
                    .and_then(|n| usize::try_from(n).ok())
                    .unwrap_or(page_limit);
                if rows.len() < reported_limit.max(1) {
                    break;
                }
            }
        }
        if page_idx + 1 >= MAX_EXPORT_PAGES {
            return Err("Transcript exceeds export page limit".into());
        }
        offset = offset
            .checked_add(rows.len())
            .filter(|&next| next > offset)
            .ok_or_else(|| "Session export pagination did not advance".to_owned())?;
    }
    let markdown = export_transcript_markdown(&resolved_title, &messages);
    Ok((resolved_title, markdown))
}

/// Target descriptor for an unopened live session export.
pub(crate) struct ExportTarget {
    pub(crate) sid: String,
    pub(crate) title: String,
    pub(crate) owner: Option<SessionMenuOwner>,
}

/// Starts an off-thread export for an unopened/uncached session from the sidebar.
pub(crate) fn export_unopened_session(
    ws: &mut WingsWorkspace,
    sid: String,
    title: String,
    owner: Option<SessionMenuOwner>,
    cx: &mut Context<WingsWorkspace>,
) {
    if validate_session_segment(&sid).is_err() {
        return cx.notify();
    }
    if !ws.is_live_mode() {
        return ws.toast(
            EXPORT_UNAVAILABLE,
            Some(OPEN_BEFORE_EXPORT.into()),
            Tone::Neutral,
            cx,
        );
    }
    if !ws.is_live_online(cx) {
        let msg = Some(s::NOTIFICATIONS_ERRORS_GATEWAY_NOT_CONNECTED.into());
        return ws.toast(s::DESKTOP_SESSION_EXPORT_FAILED, msg, Tone::Warning, cx);
    }
    if real_web_view_denied() || os_keychain_denied() {
        return ws.toast(EXPORT_UNAVAILABLE, None, Tone::Neutral, cx);
    }
    export_unopened_session_target(
        ws,
        ExportTarget { sid, title, owner },
        MAX_EXPORT_BYTES,
        |ws, resolved_title, sid, md, cx| ws.prompt_and_write_export(resolved_title, sid, md, cx),
        cx,
    );
}

#[cfg(test)]
pub(crate) fn export_unopened_session_with(
    ws: &mut WingsWorkspace,
    sid: String,
    title: String,
    max_bytes: usize,
    deliver: impl FnOnce(&mut WingsWorkspace, String, String, String, &mut Context<WingsWorkspace>)
    + 'static,
    cx: &mut Context<WingsWorkspace>,
) {
    export_unopened_session_target(
        ws,
        ExportTarget {
            sid,
            title,
            owner: None,
        },
        max_bytes,
        deliver,
        cx,
    );
}

pub(crate) fn export_unopened_session_target(
    ws: &mut WingsWorkspace,
    target: ExportTarget,
    max_bytes: usize,
    deliver: impl FnOnce(&mut WingsWorkspace, String, String, String, &mut Context<WingsWorkspace>)
    + 'static,
    cx: &mut Context<WingsWorkspace>,
) {
    let owner = target.owner.as_ref().and_then(|o| o.profile.as_deref());
    let Some(http) = crate::remote_chats::client_of(ws, owner.unwrap_or_default()) else {
        let msg = Some(s::NOTIFICATIONS_ERRORS_GATEWAY_NOT_CONNECTED.into());
        return ws.toast(s::DESKTOP_SESSION_EXPORT_FAILED, msg, Tone::Warning, cx);
    };
    let clean_sid = target.sid.trim().to_owned();
    let resolved = match resolve_session_owner(ws, &clean_sid, target.owner.as_ref(), cx) {
        Ok(r) => r,
        Err(msg) => {
            return ws.toast(
                s::DESKTOP_SESSION_EXPORT_FAILED,
                Some(msg.into()),
                Tone::Warning,
                cx,
            );
        }
    };
    let profile = resolved.profile;
    let req_conn = resolved.connection_id;
    let claim_conn = req_conn.as_deref().unwrap_or(&ws.workspace.connection_id);
    let claim_key = make_claim_key(claim_conn, &profile, &clean_sid);
    let Some(claim_id) = begin_claim(claim_key.clone(), cx) else {
        return cx.notify();
    };
    let gen_id = ws.live.connection_generation;
    let (tx, rx) = async_channel::bounded(1);
    let (req_prof, req_sid, req_title) = (profile, clean_sid.clone(), target.title);
    let spawned = std::thread::Builder::new()
        .name("wings-session-export".into())
        .spawn(move || {
            let res = fetch_unopened_export_markdown(
                &http,
                &req_prof,
                req_conn.as_deref(),
                &req_sid,
                &req_title,
                max_bytes,
            );
            let _ = tx.send_blocking(res);
        });
    if spawned.is_err() {
        cx.update_default_global::<ExportInFlight, _>(|state, _| {
            release_claim(state, &claim_key, claim_id);
        });
        let msg = Some(s::ERRORS_GENERIC_FAILURE.into());
        return ws.toast(s::DESKTOP_SESSION_EXPORT_FAILED, msg, Tone::Warning, cx);
    }
    cx.spawn(async move |weak, cx| {
        let res = rx
            .recv()
            .await
            .unwrap_or_else(|_| Err(s::ERRORS_GENERIC_FAILURE.into()));
        cx.update(|app: &mut App| end_claim(&claim_key, claim_id, app));
        let _ = weak.update(cx, |ws, cx| {
            if ws.live.connection_generation != gen_id || !ws.is_live_mode() {
                return;
            }
            match res {
                Ok((resolved_title, md)) => deliver(ws, resolved_title, clean_sid, md, cx),
                Err(err) => {
                    let msg = archive_undo::sanitize_live_error(ws, &err, cx);
                    ws.toast(s::DESKTOP_SESSION_EXPORT_FAILED, msg, Tone::Warning, cx);
                }
            }
        });
    })
    .detach();
    cx.notify();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_session_segment_rejects_traversal_and_encodes_specials() {
        for bad in ["", "   ", ".", ".."] {
            assert!(validate_session_segment(bad).is_err(), "{bad:?}");
        }
        assert_eq!(validate_session_segment(" s/1 ").unwrap(), "s%2F1");
    }

    #[test]
    fn release_claim_only_removes_matching_claim_id() {
        let mut state = ExportInFlight::default();
        let key = make_claim_key("local", "alpha", "s-1");
        state.active.insert(key.clone(), 42);
        release_claim(&mut state, &key, 41);
        assert_eq!(state.active.get(&key).copied(), Some(42));
        release_claim(&mut state, &key, 42);
        assert!(state.active.is_empty());
    }
}
