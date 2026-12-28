//! Opening a terminal on another saved machine.

use gpui::{Pixels, Point, Window};
use wings_protocol::api::Connection;
use wings_protocol::ssh_remote::is_ssh;

use super::super::{Cx, Ws, state, warn};
use super::session::Launch;
use super::{Menu, Source, add_tab, create, remember, select};
use crate::live_client::fleet_roster_fetch::fleet_sidebar_glue::fleet_machines;

/// The machines a terminal can be opened on, by connection and name, the current one first. Empty
/// when there is no other.
pub(super) fn choices(ws: &Ws) -> Vec<(String, String)> {
    let (sidebar, here) = (&ws.workspace.sidebar, &ws.workspace.connection_id);
    let others = sidebar
        .fleet_groups
        .iter()
        .filter(|g| g.connection_id != *here);
    let mut all: Vec<_> = others
        .map(|g| (g.connection_id.clone(), g.label.clone()))
        .collect();
    if !all.is_empty() {
        let label = sidebar.host_label.clone().unwrap_or_else(|| here.clone());
        all.insert(0, (here.clone(), label));
    }
    all
}

pub(super) fn open_menu(ws: &mut Ws, at: Point<Pixels>, cx: &mut Cx<'_>) {
    if !choices(ws).is_empty() {
        state(ws).terminal.menu = Some(Menu::Machines(at));
        cx.notify();
    }
}

/// Opens a terminal on `machine`: in the chat's folder on the chat's machine, and in the home
/// folder elsewhere, where the chat's folder means nothing.
pub(super) fn open_on(ws: &mut Ws, machine: &str, window: &mut Window, cx: &mut Cx<'_>) {
    let offline = super::super::view::OFFLINE;
    if machine == ws.workspace.connection_id {
        if !create(ws, window, cx) {
            warn(ws, offline, None, cx);
        }
        return;
    }
    let (entry, dir) = crate::ssh_machine::saved(ws.secondary.upstream(), machine);
    let Some(entry) = entry else {
        return warn(ws, offline, None, cx);
    };
    // The active agent also names the one an SSH machine is entered as.
    let profile = if is_ssh(&entry.url) {
        ws.workspace.active_profile.clone()
    } else {
        String::new()
    };
    let machine = machine.to_owned();
    // Reads the sign-in and may start a tunnel, so the window does not wait for it.
    let ready = crate::live_bridge::run_off_thread("wings-terminal-machine", move || {
        let client = fleet_machines::client_for(&entry, &profile, dir.as_deref())?;
        Ok::<_, String>(client.connection().clone())
    });
    cx.spawn_in(window, async move |weak, cx| {
        let ready: Result<Connection, String> = ready.await.unwrap_or_else(|| Err(String::new()));
        let _ = weak.update_in(cx, |ws, window, cx| {
            let connection = match ready {
                Ok(connection) => connection,
                Err(e) => return warn(ws, offline, Some(&e), cx),
            };
            let launch = Launch {
                profile: connection.profile.clone(),
                connection,
                cwd: String::new(),
                shells: state(ws).terminal.shells.clone(),
            };
            let chat = ws.browser_pane.tools.scope();
            let chat = chat.map(|c| (c.chat.clone(), c.profile.clone()));
            let (source, shell) = (Source::Shell(machine), Some((launch, String::new())));
            let chat = chat.unwrap_or_default();
            let id = add_tab(ws, source, chat, None, shell, window, cx);
            select(ws, id, window, cx);
            remember(ws, window, cx);
        });
    })
    .detach();
}
