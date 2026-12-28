//! A machine reached over SSH, typed into the same address field. The one button signs in with the
//! user's own `ssh`, brings the connection up once, then saves the machine and opens it.

use super::{PersistPaths, local, remote, spawn_bg};
use crate::runtime::sanitize_error_message;
use crate::upstream::connection_store::{
    ConnectionExtras, ConnectionStore, SavedConnection, unique_connection_id,
};
use crate::workspace::WingsWorkspace;
use gpui::{Context, Window};
use std::sync::Arc;
use wings_i18n::generated::strings;
use wings_i18n::host_bridge;
use wings_protocol::api::Connection;
use wings_protocol::ssh_remote::SshTarget;

pub(super) const SCHEME: &str = "ssh://";

/// The destination in `ssh://user@host:port`, a pasted `ssh user@host`, or `user@host`.
pub(super) fn address(raw: &str) -> Option<&str> {
    let text = raw.trim();
    let after = |prefix: &str| {
        let head = text.get(..prefix.len())?;
        head.eq_ignore_ascii_case(prefix)
            .then(|| &text[prefix.len()..])
    };
    let bare = || (text.contains('@') && !text.contains('/')).then_some(text);
    let found = after(SCHEME).or_else(|| after("ssh ")).or_else(bare)?;
    Some(found.trim().trim_end_matches('/'))
}

/// The machine as it will be saved. Nothing is written here.
fn entry_for(
    address: &str,
    store: &mut ConnectionStore,
) -> Result<(SavedConnection, ConnectionExtras), String> {
    let target = SshTarget::new(address, "", None, "", "")
        .map_err(|kind| host_bridge::ssh_failure(kind, "", "", ""))?;
    let entry = SavedConnection {
        id: unique_connection_id(&target.host, store.list()),
        label: target.host.clone(),
        kind: "ssh".to_owned(),
        url: target.host,
        auth_mode: "token".to_owned(),
        is_primary: true,
        ..SavedConnection::default()
    };
    let extras = ConnectionExtras {
        ssh_user: (!target.user.is_empty()).then_some(target.user),
        ssh_port: target.port,
        ..ConnectionExtras::default()
    };
    Ok((entry, extras))
}

fn save(
    paths: &PersistPaths,
    entry: SavedConnection,
    extras: ConnectionExtras,
) -> Result<(), String> {
    let mut store = ConnectionStore::with_dir(paths.conn_dir.clone());
    let mut list = store.list().to_vec();
    list.iter_mut().for_each(|c| c.is_primary = false);
    let mut all = store.all_extras();
    all.insert(entry.id.clone(), extras);
    let last = Some(entry.id.clone());
    list.push(entry);
    store
        .save_all_with_extras(list, all, last)
        .map_err(|_| strings::SETTINGS_GATEWAY_APPLY_FAILED.to_owned())?;
    local::clear_local_mode_at(&paths.setup_mode_path);
    Ok(())
}

pub(super) fn check(
    ws: &mut WingsWorkspace,
    win: &mut Window,
    cx: &mut Context<'_, WingsWorkspace>,
) {
    let ticket = remote::begin(ws, cx);
    let paths = ws.first_run.active_persist_paths();
    let dir = paths.as_ref().map(|p| p.conn_dir.clone());
    let mut store = dir
        .clone()
        .map_or_else(ConnectionStore::default, ConnectionStore::with_dir);
    let host = address(&ticket.key.url).unwrap_or_default();
    let (entry, extras) = match entry_for(host, &mut store) {
        Ok(made) => made,
        Err(err) => {
            ws.first_run.testing = false;
            ws.first_run.error = Some(err);
            return;
        }
    };
    let url = crate::ssh_machine::dialable(dir.as_deref(), entry.clone(), &extras).url;
    ws.first_run.ssh_url = Some(url.clone());
    let (backend, at) = (Arc::clone(&ws.first_run.backend), url.clone());
    spawn_bg(
        "wings-first-run-ssh",
        win,
        cx,
        move || backend.test_ssh(&at),
        move |ws, out, w, cx| {
            if !ticket.finish(ws, cx) {
                return;
            }
            let failed = || Err(strings::SETTINGS_GATEWAY_TEST_FAILED.to_owned());
            let checked = out.unwrap_or_else(failed);
            let saved = checked.and_then(|()| paths.map_or(Ok(()), |p| save(&p, entry, extras)));
            match saved {
                Ok(()) => {
                    // The connection opened by the check is the one that is used now.
                    ws.first_run.ssh_url = None;
                    let conn = Connection {
                        url,
                        ..Connection::default()
                    };
                    remote::open(ws, conn, w, cx);
                }
                Err(err) => ws.first_run.error = Some(sanitize_error_message(&err, &[])),
            }
            cx.notify();
        },
    );
}
