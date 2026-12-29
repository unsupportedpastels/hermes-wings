//! App side of the agent card's `+` and menu: a spare blank tab, a new window, export, and Screen.

use std::path::{Path, PathBuf};

use gpui::{BorrowAppContext, Context, Window};
use serde_json::json;
use wings_i18n::generated::strings as s;
use wings_protocol::core::Tab;
use wings_protocol::http_proxy::{HttpProxyClient, MAX_DOWNLOAD_BODY_BYTES, ProxyRequest};
use wings_shell::model::ToastTone as Tone;
use wings_sidebar::model::{ProfileMenuAction, ProfileMenuKind, encode_fleet_agent_target};
use wings_webview::bridge::WorkspaceOpenSpec;

use super::{archive_undo, session_move_fallback};
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::fleet_roster_fetch::fleet_sidebar_glue::fleet_machines;
use crate::live_rest::{percent_encode, shared_runtime};
use crate::workspace::WingsWorkspace;
use crate::workspace::draft_store::displayed_view_id;
use crate::workspace_actions::browser_pane::bot_screen;
use crate::workspace_actions::overview_actions::screen_spec::{
    SCREEN_WS_PREFIX, resolve_open_workspace_target,
};
use crate::workspace_mutations::norm_profile;

#[path = "profile_overlay.rs"]
mod overlay;

type C<'a> = Context<'a, WingsWorkspace>;

fn is_unused(tab: &Tab) -> bool {
    tab.chat.stored.is_empty()
        && tab.chat.id.is_empty()
        && tab.creating.is_none()
        && tab.creating_slash.is_none()
        && tab.bot_root.is_none()
        && !tab.has_draft()
}

/// An unused draft on display, and the connection and agent it belongs to.
pub(crate) struct SpareTab {
    connection: u64,
    profile: String,
    view_id: u64,
}

/// The displayed tab, when it is an unused draft that a plain new chat with the same agent should
/// take the place of instead of stacking beside it (`simplified-new-session-model.ts:14-22`).
pub(crate) fn spare_tab(ws: &WingsWorkspace, cx: &C<'_>) -> Option<SpareTab> {
    let view_id =
        displayed_view_id(ws).filter(|_| ws.is_live_mode() && !ws.live.multi_window_pinned)?;
    let client = &cx.try_global::<Pcg>()?.0;
    let tab = client.tabs.get(client.index_of(view_id)?)?;
    is_unused(tab).then(|| SpareTab {
        connection: ws.live.connection_generation,
        profile: client.profile().to_owned(),
        view_id,
    })
}

/// Closes the tab [`spare_tab`] found once another of the same agent has replaced it.
pub(crate) fn drop_spare_tab(
    ws: &mut WingsWorkspace,
    spare: Option<SpareTab>,
    window: &mut Window,
    cx: &mut C<'_>,
) {
    let Some(spare) = spare.filter(|s| s.connection == ws.live.connection_generation) else {
        return;
    };
    if !cx.has_global::<Pcg>() {
        return;
    }
    let closed = cx.update_global::<Pcg, _>(|g, _| {
        let same_agent = g.0.profile() == spare.profile;
        let at = g.0.index_of(spare.view_id);
        let at = at.filter(|at| same_agent && *at != g.0.selected)?;
        // The draft was saved on the way out, so text typed into it counts here.
        is_unused(g.0.tabs.get(at)?).then(|| g.0.close(at))
    });
    if closed.is_some() {
        ws.sync_live_after(window, cx);
    }
}

/// Runs an agent or machine menu entry; the ones that are a page open its route.
pub(super) fn handle_profile_menu(
    ws: &mut WingsWorkspace,
    action: ProfileMenuAction,
    window: &mut Window,
    cx: &mut C<'_>,
) {
    let profile = action
        .profile
        .clone()
        .unwrap_or_else(|| norm_profile(&ws.workspace.active_profile).to_owned());
    let machine = action.connection_id.clone().filter(|id| {
        let id = id.trim();
        !id.is_empty() && id != ws.workspace.connection_id
    });
    match action.kind.clone() {
        ProfileMenuKind::ExportAgent => export_agent(ws, machine, profile, cx),
        ProfileMenuKind::ManageAgent
        | ProfileMenuKind::EditAgent
        | ProfileMenuKind::EditSoul
        | ProfileMenuKind::RemoteOverride => {
            session_move_fallback::handle_profile_menu(ws, action, window, cx);
        }
        kind if machine.is_some() => {
            let key = encode_fleet_agent_target(&machine.unwrap_or_default(), &profile);
            crate::agent_meta_glue::handle(ws, &key, kind, window, cx);
        }
        ProfileMenuKind::NewWindow => crate::bootstrap::agent_window::open(ws, profile, cx),
        ProfileMenuKind::OpenScreen => open_screen(ws, &profile, window, cx),
        kind => crate::agent_meta_glue::handle(ws, &profile, kind, window, cx),
    }
}

pub(crate) fn open_screen(
    ws: &mut WingsWorkspace,
    profile: &str,
    window: &mut Window,
    cx: &mut C<'_>,
) {
    ws.dismiss_sidebar_menus();
    let connection = match ws.workspace.connection_id.as_str() {
        "" => "local",
        id => id,
    };
    let key = match connection {
        "local" => profile.to_owned(),
        id => format!("{id}::{profile}"),
    };
    let card = ws
        .workspace
        .agents
        .iter()
        .find(|a| a.card.profile == profile);
    let spec = WorkspaceOpenSpec {
        workspace_id: format!("{SCREEN_WS_PREFIX}{key}"),
        title: card.map(|a| a.card.display_name.clone()),
        surface: None,
        profile: Some(profile.to_owned()),
        connection_id: Some(connection.to_owned()),
        route: None,
        start: Some(false),
    };
    if let Ok(target) = resolve_open_workspace_target(ws, &spec) {
        // The pane reports its own failures.
        let _ = bot_screen::open_target(ws, target, window, cx);
    }
    cx.notify();
}

/// The request that writes `profile`'s archive: to `dest` on this computer, else as a download
/// (`runExportProfileFlow`, `profile-share.ts:194-250`).
fn export_request(profile: &str, dest: Option<&Path>, desktop: &str) -> ProxyRequest {
    let route = if dest.is_some() {
        "export"
    } else {
        "export/download"
    };
    let extra = json!({"desktop.json":desktop});
    let body = match dest {
        Some(path) => json!({ "extra_files": extra, "output": path.to_string_lossy() }),
        None => json!({ "extra_files": extra }),
    };
    ProxyRequest {
        method: "POST".into(),
        profile: Some(profile.to_owned()),
        path: format!("/api/profiles/{}/{route}", percent_encode(profile)),
        content_type: Some("application/json".into()),
        body: body.to_string().into_bytes(),
        ..ProxyRequest::default()
    }
}

fn run_export(
    client: &HttpProxyClient,
    profile: &str,
    dest: &Path,
    local: bool,
    look: overlay::Appearance,
) -> Result<String, String> {
    let request = export_request(profile, local.then_some(dest), &look.desktop(profile)?);
    let runtime = shared_runtime().ok_or_else(|| s::ERRORS_GENERIC_FAILURE.to_owned())?;
    let reply = runtime
        .block_on(client.forward_async_with_limit(&request, MAX_DOWNLOAD_BODY_BYTES))
        .map_err(|err| err.to_string())?;
    if !(200..=299).contains(&reply.status) {
        return Err(format!("HTTP {}", reply.status));
    }
    if local {
        let v: serde_json::Value =
            serde_json::from_slice(&reply.body).map_err(|_| s::ERRORS_GENERIC_FAILURE)?;
        return v["archive"]
            .as_str()
            .filter(|p| !p.trim().is_empty() && v["ok"] != false)
            .map(str::to_owned)
            .ok_or_else(|| s::ERRORS_GENERIC_FAILURE.into());
    }
    // A gateway without the download endpoint may answer with the app's HTML and HTTP 200.
    if !reply.body.starts_with(&[31, 139])
        || reply
            .content_type
            .to_ascii_lowercase()
            .starts_with("text/html")
    {
        return Err(s::ERRORS_GENERIC_FAILURE.into());
    }
    crate::upstream::bridge_ops::themes::atomic_write_0600(dest, &reply.body)
        .map_err(|err| err.to_string())?;
    Ok(dest.to_string_lossy().into_owned())
}

/// Reaches the gateway that has the agent.
type Reach = Box<dyn FnOnce() -> Result<HttpProxyClient, String> + Send>;

fn reach(ws: &WingsWorkspace, machine: Option<&str>, profile: &str) -> Option<Reach> {
    let Some(machine) = machine else {
        let client = ws.secondary.upstream().http_client()?;
        return Some(Box::new(move || Ok(client)));
    };
    let key = encode_fleet_agent_target(machine, profile);
    let (entry, profile, dir) = fleet_machines::route(ws, &key)?;
    Some(Box::new(move || {
        fleet_machines::client_for(&entry, &profile, dir.as_deref())
    }))
}

fn export_agent(ws: &mut WingsWorkspace, machine: Option<String>, profile: String, cx: &mut C<'_>) {
    ws.dismiss_sidebar_menus();
    // A palette action carries the combined owner key; the card menu passes its two parts.
    let (machine, profile) = match wings_protocol::remote_owner::decode(&profile) {
        Some((id, name)) if machine.as_deref().is_none_or(|m| m == id) => {
            (Some(id.to_owned()), name.to_owned())
        }
        None if !wings_protocol::remote_owner::is_remote(&profile) => (machine, profile),
        _ => return ws.toast(s::PROFILES_FAILED_EXPORT, None, Tone::Warning, cx),
    };
    if matches!(profile.trim(), "" | "." | "..")
        || profile.contains(['/', '\\'])
        || profile.chars().any(char::is_control)
    {
        return ws.toast(s::PROFILES_FAILED_EXPORT, None, Tone::Warning, cx);
    }
    let Some(client) = reach(ws, machine.as_deref(), &profile) else {
        let why = s::NOTIFICATIONS_ERRORS_GATEWAY_NOT_CONNECTED.to_owned();
        return ws.toast(s::PROFILES_FAILED_EXPORT, Some(why), Tone::Warning, cx);
    };
    let local =
        machine.is_none() && super::project_crud::open_terminal_glue::is_local_connection(ws);
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let dir = home.map_or_else(|| PathBuf::from("."), PathBuf::from);
    let picked = cx.prompt_for_new_path(&dir, Some(&format!("{profile}.tar.gz")));
    cx.spawn(async move |weak, cx| {
        let Ok(Ok(Some(dest))) = picked.await else {
            return;
        };
        let Ok(look) = weak.update(cx, |ws, _| overlay::Appearance::capture(ws)) else {
            return;
        };
        let work = async move { run_export(&client()?, &profile, &dest, local, look) };
        let result = cx.background_executor().spawn(work).await;
        let _ = weak.update(cx, |ws, cx| match result {
            Ok(saved) => ws.toast(s::PROFILES_EXPORTED, Some(saved), Tone::Success, cx),
            Err(err) => {
                let why = archive_undo::sanitize_live_error(ws, &err, cx);
                ws.toast(s::PROFILES_FAILED_EXPORT, why, Tone::Warning, cx);
            }
        });
    })
    .detach();
    cx.notify();
}

#[cfg(test)]
#[path = "menu_stay_tests.rs"]
mod menu_stay_tests;
#[cfg(test)]
#[path = "agent_menu_glue_tests.rs"]
mod tests;
