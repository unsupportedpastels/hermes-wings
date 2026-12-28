//! App-layer dispatch, slot-pinned routing, `-32601` graceful degradation, and
//! per-window caching for the 10 extension `projects.*` RPCs (`M-11`).
//!
//! RPCs are grouped as:
//! - Reads: `projects.list`, `projects.get`, `projects.for_cwd`,
//!   `projects.discover_repos`, `projects.record_repos`.
//! - Mutations: `projects.add_folder`, `projects.remove_folder`,
//!   `projects.set_primary`, `projects.archive`, `projects.set_active`.

use async_channel::Receiver;
use gpui::{BorrowAppContext, Context, Window};
use serde_json::Value;
use wings_i18n::generated::strings as s;
use wings_protocol::core::Client;
use wings_protocol::sidebar_model::PortalProject;
use wings_shell::model::ToastTone as Tone;

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::helpers::{focus_displayed_view_guard, restore_view_guard};
use crate::live_client::sync::project_reads;
use crate::workspace::draft_store::displayed_view_id;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::workspace_actions::session_actions::project_crud as crud;
use crate::workspace_actions::session_actions::project_crud::{
    resolve_create_profile, resolve_project_profile, validate_project_id,
};

#[path = "project_rpcs_state.rs"]
mod state;
#[cfg(test)]
#[path = "project_rpcs_ext_tests.rs"]
mod tests;

pub(crate) use state::ProjectRpcState;
use state::parse_list_payload;
pub(crate) use state::{PendingChat, patch_cached_project};

type Reply = Receiver<Result<Option<Value>, String>>;
type RawReply = Receiver<Result<Value, String>>;
type C<'a> = Context<'a, WingsWorkspace>;

/// User-facing hint when an older gateway replies `-32601` to a project mutation.
pub(crate) const UNSUPPORTED_PROJECT_RPC: &str =
    "Update the Hermes backend to use this project action.";

/// Advances the per-profile `projects.tree` sequence and captures `profile_rev`.
pub(crate) fn begin_tree(ws: &mut WingsWorkspace, profile: &str) -> (u64, u64) {
    let s = ws
        .live
        .projects_fetch_seq
        .entry(profile.to_owned())
        .or_default();
    *s = s.wrapping_add(1);
    let req_seq = *s;
    let (gen_id, url) = (ws.live.connection_generation, ws.gateway_url.as_deref());
    ws.live.projects_rpc.sync_target(gen_id, url);
    (req_seq, ws.live.projects_rpc.profile_rev(profile))
}

/// Records `active_id` emitted by a `projects.tree` response in `live_client`
/// unless a newer mutation or `projects.list` already advanced `profile_rev`.
pub(crate) fn on_tree(ws: &mut WingsWorkspace, profile: &str, read_rev: u64, value: &Value) {
    let (gen_id, url) = (ws.live.connection_generation, ws.gateway_url.as_deref());
    ws.live.projects_rpc.sync_target(gen_id, url);
    if ws.live.projects_rpc.is_current_rev(profile, read_rev) {
        ws.live.projects_rpc.record_active_from(profile, value);
    }
}

/// Returns `(slot, epoch)` for the slot serving `profile`, avoiding a global
/// write notification when `profile` is already on the active slot.
pub(crate) fn current_slot_epoch(profile: &str, cx: &mut C<'_>) -> Option<(u64, u128)> {
    let g = cx.try_global::<Pcg>()?;
    let slot = g.0.project_target_slot(Some(profile))?;
    if slot == g.0.agent_slot() {
        return Some((slot, g.0.sidebar_epoch.as_u128()));
    }
    cx.update_global::<Pcg, _>(|g, _| g.0.project_slot_epoch(Some(profile)))
}

/// Returns `true` when `profile` still maps to `sent_slot` on the same connection
/// epoch captured at dispatch, pruning stale unsupported flags on epoch advance.
pub(crate) fn is_slot_epoch_fresh(
    ws: &mut WingsWorkspace,
    profile: &str,
    sent_slot: u64,
    sent_epoch: Option<(u64, u128)>,
    cx: &mut C<'_>,
) -> bool {
    let cur = current_slot_epoch(profile, cx);
    if let Some((slot, epoch)) = cur
        && slot == sent_slot
    {
        ws.live.projects_rpc.prune_slot_epoch(slot, epoch);
    }
    match sent_epoch {
        Some(sent) => cur == Some(sent),
        None => cx
            .try_global::<Pcg>()
            .is_some_and(|g| g.0.project_target_slot(Some(profile)) == Some(sent_slot)),
    }
}

#[derive(Clone, Copy)]
struct DispatchSpec {
    method: &'static str,
    fail_title: Option<&'static str>,
}

fn immediate_ok(value: Option<Value>) -> Reply {
    let (tx, rx) = async_channel::bounded(1);
    let _ = tx.try_send(Ok(value));
    rx
}

fn immediate_err(msg: impl Into<String>) -> Reply {
    let (tx, rx) = async_channel::bounded(1);
    let _ = tx.try_send(Err(msg.into()));
    rx
}

fn pinned_view(ws: &WingsWorkspace) -> Option<u64> {
    if !ws.live.multi_window_pinned {
        return None;
    }
    ws.live
        .last_timeline_rev
        .map(|(v, _, _)| v)
        .or_else(|| displayed_view_id(ws))
}

/// Returns `true` when the slot owning `profile` is online without switching sockets.
pub(crate) fn is_target_online(ws: &WingsWorkspace, profile: &str, cx: &C<'_>) -> bool {
    if !ws.is_live_mode() {
        return false;
    }
    cx.try_global::<Pcg>().is_some_and(|g| {
        let on_active = g.0.project_target_slot(Some(profile)) == Some(g.0.agent_slot());
        if on_active && ws.connection_mode != ConnectionMode::Connected {
            return false;
        }
        g.0.project_target_online(Some(profile))
    })
}

/// Redraws the sidebar from the cached lists, on the displayed window's own slot. Reads nothing.
pub(crate) fn reproject(ws: &mut WingsWorkspace, cx: &mut C<'_>) {
    if !ws.is_live_mode() || !cx.has_global::<Pcg>() {
        return;
    }
    let pinned = pinned_view(ws);
    let guarded = cx.update_global::<Pcg, _>(|g, _| focus_displayed_view_guard(&mut g.0, pinned));
    let Some((_, saved)) = guarded else {
        return;
    };
    ws.project_client_now(cx);
    if saved.is_some() {
        cx.update_global::<Pcg, _>(|g, _| restore_view_guard(&mut g.0, saved));
    }
}

fn dispatch_rpc(
    ws: &mut WingsWorkspace,
    profile: String,
    spec: DispatchSpec,
    window: &mut Window,
    cx: &mut C<'_>,
    send: impl FnOnce(&mut Client, &str) -> RawReply,
    apply: impl FnOnce(
        &mut WingsWorkspace,
        &str,
        Option<u64>,
        &Value,
        &mut Window,
        &mut C<'_>,
    ) -> Result<(), &'static str>
    + 'static,
) -> Reply {
    let gen_id = ws.live.connection_generation;
    let target_url = ws.gateway_url.clone();
    ws.live
        .projects_rpc
        .sync_target(gen_id, target_url.as_deref());
    if !ws.is_live_mode() {
        return immediate_err("Live gateway mode is not active.");
    }
    if !is_target_online(ws, &profile, cx) {
        if let Some(title) = spec.fail_title {
            ws.push_toast(
                title,
                Some(s::NOTIFICATIONS_ERRORS_GATEWAY_NOT_CONNECTED.into()),
                Tone::Warning,
            );
            cx.notify();
        }
        return immediate_err(s::NOTIFICATIONS_ERRORS_GATEWAY_NOT_CONNECTED);
    }
    let Some(slot_key) = cx.global::<Pcg>().0.project_target_slot(Some(&profile)) else {
        return immediate_err(s::NOTIFICATIONS_ERRORS_GATEWAY_NOT_CONNECTED);
    };
    let target_slot = Some(slot_key);
    let slot_epoch = current_slot_epoch(&profile, cx);
    if let Some((slot, epoch)) = slot_epoch {
        ws.live.projects_rpc.prune_slot_epoch(slot, epoch);
        if ws
            .live
            .projects_rpc
            .is_unsupported(slot, epoch, spec.method)
        {
            if let Some(title) = spec.fail_title {
                ws.push_toast(title, Some(UNSUPPORTED_PROJECT_RPC.into()), Tone::Warning);
                cx.notify();
            }
            return immediate_ok(None);
        }
    }
    let read_rev = matches!(
        spec.method,
        PortalProject::METHOD_LIST | PortalProject::METHOD_GET
    )
    .then(|| ws.live.projects_rpc.profile_rev(&profile));
    let raw_rx = cx.update_global::<Pcg, _>(|g, _| send(&mut g.0, &profile));
    if let Ok(early) = raw_rx.try_recv() {
        return match early {
            Ok(val) => immediate_ok(Some(val)),
            Err(msg) => immediate_err(msg),
        };
    }
    let list_seq = (spec.method == PortalProject::METHOD_LIST)
        .then(|| ws.live.projects_rpc.next_list_seq(&profile));
    let (out_tx, out_rx) = async_channel::bounded(1);
    cx.spawn_in(window, async move |weak, cx| {
        let res = raw_rx
            .recv()
            .await
            .unwrap_or_else(|_| Err(s::ERRORS_GENERIC_FAILURE.into()));
        let _ = weak.update_in(cx, |ws, win, cx| {
            let target_ok = ws.is_live_mode()
                && ws.live.connection_generation == gen_id
                && ws.gateway_url == target_url;
            if !target_ok {
                let _ = out_tx.try_send(Err("Connection changed before reply.".into()));
                return;
            }
            ws.live
                .projects_rpc
                .sync_target(gen_id, target_url.as_deref());
            if !is_slot_epoch_fresh(ws, &profile, slot_key, slot_epoch, cx) {
                let _ = out_tx.try_send(Err("Connection changed before reply.".into()));
                return;
            }
            match res {
                Ok(val) => {
                    let stale_seq = list_seq.is_some_and(|seq| {
                        !ws.live.projects_rpc.is_current_list_seq(&profile, seq)
                    });
                    let stale_rev = read_rev
                        .is_some_and(|rev| !ws.live.projects_rpc.is_current_rev(&profile, rev));
                    if stale_seq || stale_rev {
                        let _ = out_tx.try_send(Ok(Some(val)));
                        return;
                    }
                    match apply(ws, &profile, target_slot, &val, win, cx) {
                        Ok(()) => {
                            cx.notify();
                            let _ = out_tx.try_send(Ok(Some(val)));
                        }
                        Err(msg) => {
                            if let Some(title) = spec.fail_title {
                                ws.push_toast(title, Some(msg.into()), Tone::Warning);
                                cx.notify();
                            }
                            let _ = out_tx.try_send(Err(msg.into()));
                        }
                    }
                }
                Err(err) if PortalProject::is_rpc_method_not_found(&err) => {
                    if let Some((slot, epoch)) = slot_epoch {
                        ws.live
                            .projects_rpc
                            .mark_unsupported(slot, epoch, spec.method);
                    }
                    if let Some(title) = spec.fail_title {
                        ws.push_toast(title, Some(UNSUPPORTED_PROJECT_RPC.into()), Tone::Warning);
                        cx.notify();
                    }
                    let _ = out_tx.try_send(Ok(None));
                }
                Err(err) => {
                    let msg = ws.sanitize_toast_err(&err, cx);
                    if let Some(title) = spec.fail_title {
                        ws.push_toast(title, msg.clone(), Tone::Warning);
                        cx.notify();
                    }
                    let _ = out_tx
                        .try_send(Err(msg.unwrap_or_else(|| s::ERRORS_GENERIC_FAILURE.into())));
                }
            }
        });
    })
    .detach();
    out_rx
}

fn resolve_opt_profile(ws: &WingsWorkspace, profile: Option<&str>) -> Option<String> {
    resolve_create_profile(ws, profile.unwrap_or(""))
}

fn resolve_for_project(
    ws: &WingsWorkspace,
    profile: Option<&str>,
    project_id: &str,
) -> Option<String> {
    match profile.map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => resolve_create_profile(ws, p),
        None => resolve_project_profile(ws, project_id),
    }
}

fn apply_folder_mutation(
    ws: &mut WingsWorkspace,
    profile: &str,
    target_slot: Option<u64>,
    val: &Value,
    win: &mut Window,
    cx: &mut C<'_>,
) -> Result<(), &'static str> {
    let proj = PortalProject::parse_single_result(val, profile)?;
    ws.live.projects_rpc.invalidate_listed(profile);
    patch_cached_project(ws, profile, &proj);
    // The server files chats by folder, so this one project's chats may differ now.
    let slot_active = target_slot.is_none_or(|s| cx.global::<Pcg>().0.agent_slot() == s);
    if crud::local::forget_sessions(ws, profile, &proj.id) && slot_active {
        project_reads::forget_folder(profile, &proj.id, cx);
    }
    reproject(ws, cx);
    project_reads::load_open_folders(ws, win, cx);
    Ok(())
}

impl WingsWorkspace {
    /// Returns the last active project ID cached for `profile` on the current target.
    pub fn active_project_id(&self, profile: &str) -> Option<&str> {
        let state = &self.live.projects_rpc;
        state
            .matches_target(self.live.connection_generation, self.gateway_url.as_deref())
            .then(|| state.active_for(profile))
            .flatten()
    }

    /// Returns the full listing (including archived projects) last cached for `profile`.
    pub fn listed_projects(&self, profile: &str) -> Option<&[PortalProject]> {
        let state = &self.live.projects_rpc;
        state
            .matches_target(self.live.connection_generation, self.gateway_url.as_deref())
            .then(|| state.listed_for(profile))
            .flatten()
    }

    /// Returns `true` when `method` returned JSON-RPC `-32601` on `(slot, epoch)` for this target.
    pub fn is_project_rpc_unsupported(&self, slot: u64, epoch: u128, method: &str) -> bool {
        let state = &self.live.projects_rpc;
        state.matches_target(self.live.connection_generation, self.gateway_url.as_deref())
            && state.is_unsupported(slot, epoch, method)
    }

    /// Calls `projects.list` for `profile` (defaulting to the workspace's active profile).
    /// Resolves to `Ok(None)` when the gateway replies `-32601`.
    pub fn list_projects(
        &mut self,
        profile: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Reply {
        let Some(prof) = resolve_opt_profile(self, profile) else {
            return immediate_err("Profile name is invalid.");
        };
        let spec = DispatchSpec {
            method: PortalProject::METHOD_LIST,
            fail_title: None,
        };
        dispatch_rpc(
            self,
            prof,
            spec,
            window,
            cx,
            |c, p| c.projects_list(Some(p)),
            |ws, p, _, val, _, _| {
                let (projects, active_id) = parse_list_payload(val, p)?;
                ws.live.projects_rpc.record_listed(p, projects, active_id);
                Ok(())
            },
        )
    }

    /// Calls `projects.get` for `project_id`. Resolves to `Ok(None)` on `-32601`.
    pub fn get_project(
        &mut self,
        profile: Option<&str>,
        project_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Reply {
        let (Some(pid), Some(prof)) = (
            validate_project_id(project_id),
            validate_project_id(project_id).and_then(|id| resolve_for_project(self, profile, id)),
        ) else {
            return immediate_err("Project id or profile is invalid.");
        };
        let spec = DispatchSpec {
            method: PortalProject::METHOD_GET,
            fail_title: None,
        };
        dispatch_rpc(
            self,
            prof,
            spec,
            window,
            cx,
            |c, p| c.projects_get(Some(p), pid),
            |ws, p, _, val, _, cx| {
                let proj = PortalProject::parse_single_result(val, p)?;
                ws.live.projects_rpc.upsert_listed(p, &proj);
                if patch_cached_project(ws, p, &proj) {
                    let pinned = pinned_view(ws);
                    if let Some((_, saved)) = cx.update_global::<Pcg, _>(|g, _| {
                        focus_displayed_view_guard(&mut g.0, pinned)
                    }) {
                        ws.project_client_now(cx);
                        if saved.is_some() {
                            cx.update_global::<Pcg, _>(|g, _| restore_view_guard(&mut g.0, saved));
                        }
                    }
                }
                Ok(())
            },
        )
    }

    /// Calls `projects.add_folder` to attach `path` to `project_id`, with
    /// `options = (label, is_primary)`.
    pub fn add_project_folder(
        &mut self,
        profile: Option<&str>,
        project_id: &str,
        path: &str,
        options: (Option<&str>, bool),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Reply {
        let (label, is_primary) = options;
        let Some(pid) = validate_project_id(project_id) else {
            return immediate_err("Project id is invalid.");
        };
        let Some(prof) = resolve_for_project(self, profile, pid) else {
            return immediate_err("Profile name is invalid.");
        };
        let spec = DispatchSpec {
            method: PortalProject::METHOD_ADD_FOLDER,
            fail_title: Some("Could not add folder"),
        };
        dispatch_rpc(
            self,
            prof,
            spec,
            window,
            cx,
            |c, p| c.projects_add_folder(Some(p), pid, path, label, is_primary),
            apply_folder_mutation,
        )
    }

    /// Calls `projects.remove_folder` to detach `path` from `project_id`.
    pub fn remove_project_folder(
        &mut self,
        profile: Option<&str>,
        project_id: &str,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Reply {
        let Some(pid) = validate_project_id(project_id) else {
            return immediate_err("Project id is invalid.");
        };
        let Some(prof) = resolve_for_project(self, profile, pid) else {
            return immediate_err("Profile name is invalid.");
        };
        let spec = DispatchSpec {
            method: PortalProject::METHOD_REMOVE_FOLDER,
            fail_title: Some("Could not remove folder"),
        };
        dispatch_rpc(
            self,
            prof,
            spec,
            window,
            cx,
            |c, p| c.projects_remove_folder(Some(p), pid, path),
            apply_folder_mutation,
        )
    }

    /// Calls `projects.set_primary` to promote `path` as `project_id`'s primary folder.
    pub fn set_project_primary_folder(
        &mut self,
        profile: Option<&str>,
        project_id: &str,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Reply {
        let Some(pid) = validate_project_id(project_id) else {
            return immediate_err("Project id is invalid.");
        };
        let Some(prof) = resolve_for_project(self, profile, pid) else {
            return immediate_err("Profile name is invalid.");
        };
        let spec = DispatchSpec {
            method: PortalProject::METHOD_SET_PRIMARY,
            fail_title: Some("Could not set primary folder"),
        };
        dispatch_rpc(
            self,
            prof,
            spec,
            window,
            cx,
            |c, p| c.projects_set_primary(Some(p), pid, path),
            apply_folder_mutation,
        )
    }

    /// Calls `projects.archive` (`restore = false` archives, `restore = true` restores).
    pub fn archive_project(
        &mut self,
        profile: Option<&str>,
        project_id: &str,
        restore: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Reply {
        let Some(pid) = validate_project_id(project_id) else {
            return immediate_err("Project id is invalid.");
        };
        let Some(prof) = resolve_for_project(self, profile, pid) else {
            return immediate_err("Profile name is invalid.");
        };
        let fail_title = if restore {
            s::DESKTOP_UNARCHIVE_FAILED
        } else {
            s::DESKTOP_ARCHIVE_FAILED
        };
        let spec = DispatchSpec {
            method: PortalProject::METHOD_ARCHIVE,
            fail_title: Some(fail_title),
        };
        dispatch_rpc(
            self,
            prof,
            spec,
            window,
            cx,
            |c, p| c.projects_archive(Some(p), pid, restore),
            |ws, p, _, val, _, cx| {
                let (projects, active_id) = parse_list_payload(val, p)?;
                for proj in &projects {
                    patch_cached_project(ws, p, proj);
                }
                ws.live.projects_rpc.record_listed(p, projects, active_id);
                reproject(ws, cx);
                Ok(())
            },
        )
    }

    /// Calls `projects.set_active` (`project_id = None` clears the active project).
    pub fn set_active_project(
        &mut self,
        profile: Option<&str>,
        project_id: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Reply {
        let pid = match project_id {
            Some(raw) => match validate_project_id(raw) {
                Some(valid) => Some(valid),
                None => return immediate_err("Project id is invalid."),
            },
            None => None,
        };
        let prof = match pid {
            Some(id) => resolve_for_project(self, profile, id),
            None => resolve_opt_profile(self, profile),
        };
        let Some(prof) = prof else {
            return immediate_err("Profile name is invalid.");
        };
        let spec = DispatchSpec {
            method: PortalProject::METHOD_SET_ACTIVE,
            fail_title: Some("Could not switch active project"),
        };
        dispatch_rpc(
            self,
            prof,
            spec,
            window,
            cx,
            |c, p| c.projects_set_active(Some(p), pid),
            |ws, p, _, val, _, _| {
                if !val.is_object() {
                    return Err("Unexpected projects.set_active reply.");
                }
                let active_id = PortalProject::parse_active_id(val)?;
                ws.live.projects_rpc.record_active_id(p, active_id);
                crud::sidebar_projects::sync_active(ws);
                Ok(())
            },
        )
    }

    /// Calls `projects.for_cwd` (`cwd = None` or blank queries the gateway default cwd).
    pub fn project_for_cwd_rpc(
        &mut self,
        profile: Option<&str>,
        cwd: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Reply {
        let Some(prof) = resolve_opt_profile(self, profile) else {
            return immediate_err("Profile name is invalid.");
        };
        let spec = DispatchSpec {
            method: PortalProject::METHOD_FOR_CWD,
            fail_title: None,
        };
        dispatch_rpc(
            self,
            prof,
            spec,
            window,
            cx,
            |c, p| c.projects_for_cwd(Some(p), cwd),
            |_, _, _, val, _, _| PortalProject::validate_for_cwd_reply(val),
        )
    }

    /// Calls `projects.discover_repos` (`scan = true` asks the host to walk policy roots).
    pub fn discover_project_repos(
        &mut self,
        profile: Option<&str>,
        scan: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Reply {
        let Some(prof) = resolve_opt_profile(self, profile) else {
            return immediate_err("Profile name is invalid.");
        };
        let spec = DispatchSpec {
            method: PortalProject::METHOD_DISCOVER_REPOS,
            fail_title: None,
        };
        dispatch_rpc(
            self,
            prof,
            spec,
            window,
            cx,
            |c, p| c.projects_discover_repos(Some(p), scan),
            |_, _, _, val, _, _| PortalProject::validate_discover_repos_reply(val),
        )
    }

    /// Calls `projects.record_repos` to persist desktop-scanned repo roots and policy.
    pub fn record_project_repos(
        &mut self,
        profile: Option<&str>,
        repos: Option<&[Value]>,
        discovery_policy: Option<&Value>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Reply {
        let Some(prof) = resolve_opt_profile(self, profile) else {
            return immediate_err("Profile name is invalid.");
        };
        let spec = DispatchSpec {
            method: PortalProject::METHOD_RECORD_REPOS,
            fail_title: None,
        };
        dispatch_rpc(
            self,
            prof,
            spec,
            window,
            cx,
            |c, p| c.projects_record_repos(Some(p), repos, discovery_policy),
            |_, _, _, val, _, _| PortalProject::validate_record_repos_reply(val),
        )
    }
}
