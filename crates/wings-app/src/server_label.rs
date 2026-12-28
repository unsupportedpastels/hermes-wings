//! Friendly server display-name validation, lookup, persistence, and rename modal flow.
//!
//! Persists custom labels strictly inside existing [`SavedConnection::label`]
//! entries in `connections.json` (no extra config files). When no custom label
//! is configured, every surface falls back to [`short_host_label`] or the
//! existing redacted URL so resting layouts stay unchanged.

use gpui::{Context, Focusable, Window};
use serde_json::Value;
use wings_protocol::api::Connection;
use wings_protocol::core::{Client, Phase};
use wings_protocol::credentials::normalize_base_url;
use wings_shell::model::{StatusBarModel, ToastTone};
use wings_sidebar::model::SidebarAction;

use crate::connect_card::{connecting_status_label, normalize_gateway_url};
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_project::{cache, live_project_glue::roster_recovery_reason, short_host_label};
use crate::live_project_rows::{build_live_status_bar, build_roster_snapshot_for};
use crate::rename_modal::{
    RenameServerTarget, RenameSessionState, SESSION_PLACEHOLDER, normalize_single_line_text,
};
use crate::runtime::{gateway_bridge_mode, redact_display_url};
use crate::upstream::GatewayPortalUpstream;
use crate::upstream::connection_store::{
    LOCAL_CONNECTION_ID, SavedConnection, default_label, host_label, unique_connection_id,
};
use crate::workspace::WingsWorkspace;

/// Maximum permitted server display name length in Unicode scalar values.
pub const MAX_SERVER_LABEL_CHARS: usize = 64;

/// Command palette identifier for opening the server display name modal.
pub(crate) const CMD_RENAME_SERVER: &str = "cmd:rename-server";

/// Validation error returned when a proposed display name exceeds [`MAX_SERVER_LABEL_CHARS`].
pub(crate) const TOO_LONG_SERVER_LABEL_ERR: &str = "Display name must be 64 characters or fewer.";

/// Error returned when attempting to rename the implicit local gateway connection.
pub(crate) const LOCAL_RENAME_ERR: &str = "The local connection cannot be renamed.";

fn is_local_id(connection_id: Option<&str>) -> bool {
    connection_id.is_some_and(|s| s.trim().eq_ignore_ascii_case(LOCAL_CONNECTION_ID))
}

fn is_local_kind(kind: &str) -> bool {
    kind.trim().eq_ignore_ascii_case("local")
}

enum RenameTarget {
    Ready(RenameServerTarget, String),
    Local,
    None,
}

/// Extracts the explicit `label` (or optional fallback key) from a bridge payload.
/// An explicit blank string `"label": ""` resets to `host_label(url, kind)`, while
/// an omitted or `null` `"label"` falls back to `fallback` or `""` (preserve existing).
pub(crate) fn parse_bridge_label(
    obj: &serde_json::Map<String, Value>,
    fallback: Option<&str>,
    url: &str,
    kind: &str,
) -> String {
    match obj.get("label").and_then(Value::as_str).map(str::trim) {
        Some("") => host_label(url, kind),
        Some(s) => s.to_owned(),
        None => fallback
            .and_then(|k| crate::upstream::connection_store::opt_str(obj, k))
            .unwrap_or("")
            .to_owned(),
    }
}

/// Validates and normalizes a proposed server display name.
///
/// Strips control, bidi, and zero-width characters, collapses whitespace, and
/// maps an empty result to `Ok(None)` (meaning reset to the default hostname).
pub fn validate_server_label(raw: &str) -> Result<Option<String>, &'static str> {
    let normalized = normalize_single_line_text(raw);
    if normalized.is_empty() {
        return Ok(None);
    }
    if normalized.chars().count() > MAX_SERVER_LABEL_CHARS {
        return Err(TOO_LONG_SERVER_LABEL_ERR);
    }
    Ok(Some(normalized))
}

fn norm_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    normalize_base_url(&redact_display_url(trimmed))
}

/// Returns `true` when `conn.label` differs from its default hostname/URL label.
pub(crate) fn is_custom_saved(conn: &SavedConnection) -> bool {
    is_custom_label(&conn.label, &conn.url, &conn.kind)
}

/// Returns `true` when `label` is non-empty and differs from the default host/URL labels.
pub(crate) fn is_custom_label(label: &str, url: &str, kind: &str) -> bool {
    let trimmed = label.trim();
    if trimmed.is_empty() {
        return false;
    }
    let norm = norm_url(url);
    trimmed != short_host_label(url)
        && trimmed != short_host_label(&norm)
        && trimmed != host_label(url, kind)
        && trimmed != default_label(kind, &norm)
        && trimmed != default_label(kind, url.trim())
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
struct HostLabelEntry {
    id: String,
    norm_url: String,
    raw_url: String,
    profile: String,
    kind: String,
    label: String,
    is_primary: bool,
}

/// In-memory snapshot of saved connection display names synced from `ConnectionStore`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct HostLabelMap {
    entries: Vec<HostLabelEntry>,
}

impl HostLabelMap {
    /// Builds a [`HostLabelMap`] from a slice of [`SavedConnection`] records.
    pub(crate) fn from_connections(list: &[SavedConnection]) -> Self {
        let entries = list
            .iter()
            .map(|c| HostLabelEntry {
                id: c.id.trim().to_owned(),
                norm_url: norm_url(&c.url),
                raw_url: c.url.trim().to_owned(),
                profile: c.profile.trim().to_owned(),
                kind: c.kind.trim().to_owned(),
                label: c.label.trim().to_owned(),
                is_primary: c.is_primary,
            })
            .collect();
        Self { entries }
    }

    /// Refreshes entries from `up`'s cached connection list; returns `true` when changed.
    pub(crate) fn sync_from_upstream(&mut self, up: &GatewayPortalUpstream) -> bool {
        let next = up.with_cached_connections(Self::from_connections);
        if self.entries == next.entries {
            false
        } else {
            self.entries = next.entries;
            true
        }
    }

    fn find_for_url(&self, url: &str, profile: &str) -> Option<&HostLabelEntry> {
        let want_url = norm_url(url);
        if want_url.is_empty() {
            return None;
        }
        let has_label = |e: &&HostLabelEntry| e.norm_url == want_url && !e.label.is_empty();
        let want_profile = profile.trim();
        if !want_profile.is_empty()
            && let Some(hit) = self
                .entries
                .iter()
                .find(|e| has_label(e) && e.profile == want_profile)
        {
            return Some(hit);
        }
        self.entries
            .iter()
            .find(|e| has_label(e) && e.profile.is_empty() && e.is_primary)
            .or_else(|| {
                self.entries
                    .iter()
                    .find(|e| has_label(e) && e.profile.is_empty())
            })
            .or_else(|| self.entries.iter().find(has_label))
    }

    /// Returns a custom display name only when it is non-empty and differs from the default host.
    pub(crate) fn custom_for_url(&self, url: &str, profile: &str) -> Option<String> {
        if let Some((_, label)) = wings_protocol::ssh_remote::machine_at(url) {
            return Some(label);
        }
        let entry = self.find_for_url(url, profile)?;
        is_custom_label(&entry.label, url, &entry.kind).then(|| entry.label.clone())
    }

    /// Resolves the effective display label for `(url, profile)` along with whether it is custom.
    pub(crate) fn resolve_with_custom(&self, url: &str, profile: &str) -> (String, bool) {
        match self.custom_for_url(url, profile) {
            Some(custom) => (custom, true),
            None => (short_host_label(url), false),
        }
    }

    /// Resolves the effective display label for `(url, profile)`, falling back to `short_host_label`.
    pub(crate) fn resolve_for_url(&self, url: &str, profile: &str) -> String {
        self.resolve_with_custom(url, profile).0
    }

    /// Returns the connecting toast message: custom label if set, else `display_url`.
    pub(crate) fn connecting_toast(&self, conn: &Connection, display_url: String) -> String {
        self.custom_for_url(&conn.url, &conn.profile)
            .unwrap_or(display_url)
    }
}

/// Syncs `live.host_labels` from `up`'s cached connections without a long method chain.
pub(crate) fn sync_live(live: &mut crate::live_client::LiveState, up: &GatewayPortalUpstream) {
    live.host_labels.sync_from_upstream(up);
}

/// Builds a live [`StatusBarModel`], preserving custom display names containing `#`, `?`, or `@`.
pub(crate) fn build_status_bar(
    client: &Client,
    host_label_text: &str,
    host_labels: &HostLabelMap,
) -> StatusBarModel {
    let mut bar = build_live_status_bar(client, host_label_text);
    if let Some(url) = client.gateway_url()
        && let Some(custom) = host_labels.custom_for_url(url, client.profile())
    {
        bar.host = Some(custom);
    }
    bar
}

/// Returns the saved-connection pill text for the Connect card.
pub(crate) fn connect_card_saved(ws: &WingsWorkspace, saved_url: &str) -> String {
    ws.live
        .host_labels
        .custom_for_url(saved_url, &ws.workspace.active_profile)
        .unwrap_or_else(|| redact_display_url(saved_url))
}

/// Returns the dialing status banner text for the Connect card.
pub(crate) fn connect_card_dialing(ws: &WingsWorkspace, gw_raw: &str) -> String {
    let trimmed = gw_raw.trim();
    let lookup = if !trimmed.is_empty() {
        let normalized = normalize_gateway_url(trimmed);
        if normalized.is_empty() {
            trimmed.to_owned()
        } else {
            normalized
        }
    } else {
        ws.gateway_url
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                ws.live
                    .saved_connection
                    .as_ref()
                    .map(|s| s.url.as_str())
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or_default()
            .to_owned()
    };
    if let Some(custom) = ws
        .live
        .host_labels
        .custom_for_url(&lookup, &ws.workspace.active_profile)
    {
        format!("Connecting to {custom}…")
    } else {
        connecting_status_label(gw_raw)
    }
}

fn find_entry_index(
    list: &[SavedConnection],
    connection_id: Option<&str>,
    want_url: &str,
    profile: &str,
) -> Option<usize> {
    if let Some(cid) = connection_id
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(LOCAL_CONNECTION_ID))
        && let Some(pos) = list.iter().position(|c| c.id == cid)
    {
        return Some(pos);
    }
    if want_url.is_empty() {
        return None;
    }
    let prof = profile.trim();
    if !prof.is_empty()
        && let Some(pos) = list
            .iter()
            .position(|c| norm_url(&c.url) == want_url && c.profile.trim() == prof)
    {
        return Some(pos);
    }
    list.iter()
        .position(|c| norm_url(&c.url) == want_url && c.profile.trim().is_empty() && c.is_primary)
        .or_else(|| {
            list.iter()
                .position(|c| norm_url(&c.url) == want_url && c.profile.trim().is_empty())
        })
        .or_else(|| list.iter().position(|c| norm_url(&c.url) == want_url))
}

/// Persists (or resets when `new_label` is `None`) `SavedConnection.label` in `connections.json`,
/// preserving existing `extras` and `last_used`, and returns the resulting effective display label.
#[cfg(test)]
pub(crate) fn save_server_display_name(
    up: &GatewayPortalUpstream,
    url: &str,
    connection_id: Option<&str>,
    profile: &str,
    new_label: Option<&str>,
) -> Result<String, String> {
    save_server_display_name_with_id(up, url, connection_id, profile, new_label)
        .map(|(_, label)| label)
}

fn save_server_display_name_with_id(
    up: &GatewayPortalUpstream,
    url: &str,
    connection_id: Option<&str>,
    profile: &str,
    new_label: Option<&str>,
) -> Result<(Option<String>, String), String> {
    if is_local_id(connection_id) {
        return Err(LOCAL_RENAME_ERR.into());
    }
    let want_url = norm_url(url);
    let clean_next = new_label.map(str::trim).filter(|s| !s.is_empty());
    up.with_store(|s| {
        let mut list = s.list().to_vec();
        if let Some(err) = s.load_error() {
            return Err(err.to_owned());
        }
        let (extras, last_used) = (s.all_extras(), s.last_used_id().map(str::to_owned));
        let (saved_id, effective) =
            if let Some(pos) = find_entry_index(&list, connection_id, &want_url, profile) {
                let entry = &mut list[pos];
                if is_local_kind(&entry.kind) {
                    return Err(LOCAL_RENAME_ERR.into());
                }
                let effective_url = if want_url.is_empty() {
                    entry.url.clone()
                } else {
                    want_url.clone()
                };
                match clean_next {
                    Some(label) => {
                        entry.label = label.to_owned();
                        let eff = if is_custom_label(label, &effective_url, &entry.kind) {
                            label.to_owned()
                        } else {
                            short_host_label(&effective_url)
                        };
                        (Some(entry.id.clone()), eff)
                    }
                    None => {
                        let reset = host_label(&entry.url, &entry.kind);
                        entry.label = reset.clone();
                        let short = short_host_label(&effective_url);
                        let eff = if short.is_empty() { reset } else { short };
                        (Some(entry.id.clone()), eff)
                    }
                }
            } else {
                if want_url.is_empty() {
                    return Err("No server address is configured.".into());
                }
                let kind = gateway_bridge_mode(Some(&want_url)).to_owned();
                if kind == "local" {
                    return Err(LOCAL_RENAME_ERR.into());
                }
                let Some(label) = clean_next else {
                    return Ok((None, short_host_label(&want_url)));
                };
                let seed = host_label(&want_url, &kind);
                let id = unique_connection_id(&seed, &list);
                let is_primary = !list.iter().any(|c| c.is_primary);
                list.push(SavedConnection {
                    id: id.clone(),
                    label: label.to_owned(),
                    kind: kind.clone(),
                    url: want_url.clone(),
                    auth_mode: "token".to_owned(),
                    oauth_connected: false,
                    profile: String::new(),
                    is_primary,
                });
                let eff = if is_custom_label(label, &want_url, &kind) {
                    label.to_owned()
                } else {
                    short_host_label(&want_url)
                };
                (Some(id), eff)
            };
        s.save_all_with_extras(list, extras, last_used)
            .map_err(|e| e.to_string())?;
        Ok((saved_id, effective))
    })
}

/// Dispatches `OpenGatewayMenu` / `RenameGateway` sidebar actions, guarding fixture mode.
pub(crate) fn dispatch_sidebar_action(
    ws: &mut WingsWorkspace,
    action: &SidebarAction,
    w: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    match action {
        SidebarAction::OpenGatewayMenu { connection_id, .. } => {
            if ws.is_live_mode() && ws.workspace.sidebar.apply(action.clone()) {
                crate::machine_menu::describe(ws, connection_id.as_deref(), cx);
                cx.notify();
            }
            true
        }
        SidebarAction::RenameGateway { connection_id } => {
            begin_rename_server(ws, connection_id.clone(), w, cx);
            true
        }
        _ => false,
    }
}

/// Opens the rename modal targeting the primary server (used by `cmd:rename-server`).
pub(crate) fn open_primary(
    ws: &mut WingsWorkspace,
    w: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    begin_rename_server(ws, None, w, cx);
}

fn resolve_rename_target(
    ws: &WingsWorkspace,
    connection_id: Option<String>,
    cx: &Context<WingsWorkspace>,
) -> RenameTarget {
    if is_local_id(connection_id.as_deref()) {
        return RenameTarget::Local;
    }
    let cid = connection_id
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    if let Some(id) = cid
        && let Some(entry) = ws.live.host_labels.entries.iter().find(|e| e.id == id)
    {
        if is_local_kind(&entry.kind) {
            return RenameTarget::Local;
        }
        let default = short_host_label(&entry.raw_url);
        let default_label = if default.is_empty() {
            host_label(&entry.raw_url, &entry.kind)
        } else {
            default
        };
        let current = if is_custom_label(&entry.label, &entry.raw_url, &entry.kind) {
            entry.label.clone()
        } else {
            String::new()
        };
        return RenameTarget::Ready(
            RenameServerTarget {
                url: entry.raw_url.clone(),
                connection_id: Some(id),
                profile: entry.profile.clone(),
                default_label,
            },
            current,
        );
    }
    let client_url = cx
        .try_global::<Pcg>()
        .and_then(|g| g.0.gateway_url().map(str::to_owned));
    let Some(url) = [
        client_url,
        ws.gateway_url.clone(),
        ws.live.saved_connection.as_ref().map(|s| s.url.clone()),
        ws.options.gateway_url.clone(),
        ws.secondary.upstream().with_cached_connections(|list| {
            list.iter().find(|c| c.is_primary).map(|c| c.url.clone())
        }),
    ]
    .into_iter()
    .flatten()
    .map(|u| u.trim().to_owned())
    .find(|u| !u.is_empty()) else {
        return RenameTarget::None;
    };
    let profile = cx
        .try_global::<Pcg>()
        .map(|g| g.0.profile().to_owned())
        .unwrap_or_else(|| ws.workspace.active_profile.clone());
    let existing = ws.live.host_labels.find_for_url(&url, &profile);
    if existing.map_or_else(
        || gateway_bridge_mode(Some(&url)) == "local",
        |e| is_local_kind(&e.kind),
    ) {
        return RenameTarget::Local;
    }
    let short = short_host_label(&url);
    let default_label = if short.is_empty() {
        host_label(&url, gateway_bridge_mode(Some(&url)))
    } else {
        short
    };
    let current = ws
        .live
        .host_labels
        .custom_for_url(&url, &profile)
        .unwrap_or_default();
    RenameTarget::Ready(
        RenameServerTarget {
            url,
            connection_id: None,
            profile,
            default_label,
        },
        current,
    )
}

/// Opens the deferred rename modal for the requested (or primary) server in live mode.
pub(crate) fn begin_rename_server(
    ws: &mut WingsWorkspace,
    connection_id: Option<String>,
    w: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let connection_id = crate::ssh_machine::rename_id(connection_id, cx);
    let dismissed = ws.dismiss_sidebar_menus();
    if !ws.is_live_mode() || ws.delete.as_ref().is_some_and(|d| d.busy) {
        if dismissed {
            cx.notify();
        }
        return;
    }
    ws.live
        .host_labels
        .sync_from_upstream(ws.secondary.upstream());
    let (target, current) = match resolve_rename_target(ws, connection_id, cx) {
        RenameTarget::Ready(target, current) => (target, current),
        RenameTarget::Local => {
            ws.push_toast(
                "Local server cannot be renamed",
                Some(LOCAL_RENAME_ERR.to_owned()),
                ToastTone::Neutral,
            );
            cx.notify();
            return;
        }
        RenameTarget::None => {
            ws.push_toast(
                "No server configured",
                Some("Connect to a server first.".to_owned()),
                ToastTone::Neutral,
            );
            cx.notify();
            return;
        }
    };
    ws.rename_input.update(cx, |i, cx| {
        i.set_placeholder(target.default_label.clone(), cx);
        i.set_text(current.clone(), cx);
        if !current.is_empty() {
            i.select_all();
        }
        cx.notify();
    });
    (ws.delete, ws.pending_focus_root) = (None, false);
    ws.image_lightbox.clear();
    crate::menu_gate::remember_dialog_opener(ws, Some(w), cx);
    ws.rename = Some(RenameSessionState::new_server(target, current));
    (
        ws.workspace.composer.focused,
        ws.workspace.sidebar.search_focused,
    ) = (false, false);
    w.focus(&ws.rename_input.read(cx).focus_handle(cx), cx);
    cx.notify();
}

/// Handles `confirm_rename_session` when the active rename modal targets a server.
pub(crate) fn try_confirm_rename(
    ws: &mut WingsWorkspace,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    if ws
        .rename
        .as_ref()
        .is_some_and(RenameSessionState::is_server)
    {
        confirm_rename_server(ws, cx);
        true
    } else {
        false
    }
}

/// Validates, persists, and applies the active server display-name modal.
pub(crate) fn confirm_rename_server(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    let Some((target, original)) = ws.rename.as_ref().and_then(|s| {
        s.server_target()
            .cloned()
            .map(|t| (t, s.original_title.clone()))
    }) else {
        return;
    };
    if !ws.is_live_mode() {
        return ws.cancel_rename_session(None, cx);
    }
    let raw = ws.rename_input.read(cx).text().to_owned();
    let next = match validate_server_label(&raw) {
        Ok(val) => val,
        Err(msg) => return ws.set_rename_error(msg, cx),
    };
    if next.as_deref().unwrap_or("") == original.trim() {
        return ws.cancel_rename_session(None, cx);
    }
    let (saved_id, effective) = match save_server_display_name_with_id(
        ws.secondary.upstream(),
        &target.url,
        target.connection_id.as_deref(),
        &target.profile,
        next.as_deref(),
    ) {
        Ok(pair) => pair,
        Err(err) => return ws.set_rename_error(&err, cx),
    };
    ws.rename = None;
    ws.rename_input.update(cx, |i, cx| {
        i.clear(cx);
        i.set_placeholder(SESSION_PLACEHOLDER, cx);
    });
    ws.pending_focus_root = true;
    ws.live
        .host_labels
        .sync_from_upstream(ws.secondary.upstream());
    ws.live.project_cache.clear();
    let target_norm = norm_url(&target.url);
    let client_url = cx
        .try_global::<Pcg>()
        .and_then(|g| g.0.gateway_url().map(str::to_owned));
    let is_primary = target.connection_id.is_none()
        || target.connection_id.as_deref() == Some(ws.workspace.connection_id.as_str())
        || client_url
            .as_deref()
            .is_some_and(|u| !target_norm.is_empty() && norm_url(u) == target_norm);
    if is_primary {
        ws.workspace.host_label = effective.clone();
        ws.workspace.sidebar.host_label = Some(effective.clone());
        ws.shell.status_bar.host = Some(effective.clone());
    }
    if let Some(cid) = saved_id.as_deref() {
        update_fleet_label(ws, cid, &effective);
    }
    ws.live.fleet_roster_fetched_at = None;
    if client_url.is_some() {
        ws.project_client_now(cx);
    }
    push_roster_snapshot(ws, cx);
    ws.secondary.notify_connection_changed(cx);
    let toast_title = if next.is_some() && effective != target.default_label {
        "Server display name updated"
    } else {
        "Server display name reset"
    };
    ws.push_toast(toast_title, Some(effective), ToastTone::Success);
    cx.notify();
}

fn update_fleet_label(ws: &mut WingsWorkspace, connection_id: &str, label: &str) {
    for group in &mut ws.workspace.sidebar.fleet_groups {
        if group.connection_id == connection_id {
            group.label = label.to_owned();
        }
    }
    if let Some(roster) = ws.live.cached_fleet_roster.as_mut() {
        let mut changed = false;
        for src in &mut roster.sources {
            if src.connection_id == connection_id && src.label != label {
                src.label = label.to_owned();
                changed = true;
            }
        }
        for agent in &mut roster.agents {
            if agent.connection_id == connection_id && agent.connection_label != label {
                agent.connection_label = label.to_owned();
                changed = true;
            }
        }
        if changed {
            ws.live.project_cache.bump_fleet_roster_rev();
        }
    }
}

fn sync_fleet_labels_from_map(ws: &mut WingsWorkspace) {
    let pairs: Vec<(String, String)> = ws
        .live
        .host_labels
        .entries
        .iter()
        .filter(|e| !e.id.is_empty() && !e.label.is_empty())
        .map(|e| (e.id.clone(), e.label.clone()))
        .collect();
    for (cid, label) in pairs {
        update_fleet_label(ws, &cid, &label);
    }
}

fn apply_snapshot_label(snap: &mut (Value, Value), cid: &str, label: &str) {
    for (arr, field) in [(&mut snap.1, "label"), (&mut snap.0, "connectionLabel")] {
        if let Some(items) = arr.as_array_mut() {
            for item in items {
                if item.get("connectionId").and_then(Value::as_str) == Some(cid)
                    && let Some(obj) = item.as_object_mut()
                {
                    obj.insert(field.to_owned(), Value::String(label.to_owned()));
                }
            }
        }
    }
}

fn push_roster_snapshot(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    let Some(g) = cx.try_global::<Pcg>() else {
        return;
    };
    let c = &g.0;
    let online = c.phase == Phase::Online;
    let ws_cid = ws.workspace.connection_id.trim();
    let pid = if gateway_bridge_mode(c.gateway_url()) == "local" || ws_cid.is_empty() {
        LOCAL_CONNECTION_ID
    } else {
        ws_cid
    };
    let hit = online
        .then_some(ws.live.cached_fleet_roster.as_ref())
        .flatten()
        .filter(|r| r.sources.first().is_some_and(|s| s.connection_id == pid));
    let (snap, key) = if let Some(r) = hit {
        let rev = ws.live.project_cache.fleet_roster_rev();
        (
            r.to_desktop_json(),
            cache::fleet_roster_emit_key(rev, r, pid),
        )
    } else if c.gateway_url().is_none() && ws.live.last_roster_snapshot.is_none() {
        return;
    } else {
        let cid = Some(ws.workspace.connection_id.as_str());
        let lost_err = (c.phase == Phase::Lost).then(|| roster_recovery_reason(c));
        let mut snap = build_roster_snapshot_for(c, cid);
        if let Some(url) = c.gateway_url()
            && let Some(custom) = ws.live.host_labels.custom_for_url(url, c.profile())
        {
            apply_snapshot_label(&mut snap, pid, &custom);
        }
        (
            snap,
            cache::fallback_roster_emit_key(c, cid, lost_err.as_deref()),
        )
    };
    ws.live.project_cache.record_roster_json_build();
    if ws.live.last_roster_snapshot.as_ref() != Some(&snap) {
        ws.secondary.publish_roster(&snap, cx);
        ws.live.last_roster_snapshot = Some(snap);
    }
    ws.live.project_cache.set_roster_key(key);
}

/// Syncs `host_labels` after a bridge call (e.g. `connections.save`) and re-projects on change.
pub(crate) fn refresh_if_changed(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    if ws.is_live_mode()
        && ws
            .live
            .host_labels
            .sync_from_upstream(ws.secondary.upstream())
    {
        ws.live.project_cache.clear();
        ws.live.fleet_roster_fetched_at = None;
        sync_fleet_labels_from_map(ws);
        ws.project_client_now(cx);
        push_roster_snapshot(ws, cx);
        cx.notify();
    }
}

#[cfg(test)]
#[path = "server_label_tests.rs"]
mod tests;
