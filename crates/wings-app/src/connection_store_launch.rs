//! "At startup, return to the last used machine": which saved machine opens
//! first, and keeping the chosen primary machine when another one is opened.

use super::{
    CONNECTIONS_FILE_NAME, ConnectionStore, LOCAL_CONNECTION_ID, Path, cred_dir, dir_ok_or_missing,
    load_registry_from, normalize_base_url, open_credential_store, os_keychain_denied,
};
use crate::connect_card::{LastConnection, restore_connection_from, sync_connection_store};
use crate::workspace::DEFAULT_GATEWAY_URL;
use wings_protocol::api::Connection;
use wings_protocol::credentials::CredentialStore;

impl ConnectionStore {
    /// `true` when the user chose to start on the primary machine. Until then
    /// Wings starts on the machine it was last connected to.
    pub fn launch_primary(&mut self) -> bool {
        self.list();
        self.data.launch_primary
    }
    pub fn set_launch_primary(&mut self, on: bool) -> Result<(), String> {
        let list = self.list().to_vec();
        let before = std::mem::replace(&mut self.data.launch_primary, on);
        let saved = self.save_all(list).map_err(|e| e.to_string());
        if saved.is_err() {
            self.data.launch_primary = before;
        }
        saved
    }
}

/// The machine to open at startup, by the user's choice.
pub(crate) fn restore_at_launch(
    store: &CredentialStore,
    last: Option<&Path>,
    dir: Option<&Path>,
) -> (Option<LastConnection>, Option<Connection>) {
    chosen_at_launch(store, dir).map_or_else(
        || restore_connection_from(store, last, dir),
        |(last, conn)| (Some(last), conn),
    )
}

/// The machine the saved list itself names: the primary one when the user chose to start there,
/// or the SSH machine that was open last. `None` leaves it to the last connection.
pub(crate) fn chosen_at_launch(
    store: &CredentialStore,
    dir: Option<&Path>,
) -> Option<(LastConnection, Option<Connection>)> {
    let registry = load_registry_from(&dir?.join(CONNECTIONS_FILE_NAME)).ok()?;
    let first = registry.entries.iter().find(|c| {
        if registry.launch_primary {
            c.is_primary
        } else {
            registry.last_used.as_deref() == Some(c.id.as_str())
        }
    });
    if let Some(entry) = first.filter(|c| c.kind == "ssh") {
        let ext = registry.extras.get(&entry.id).cloned().unwrap_or_default();
        let entry = crate::ssh_machine::dialable(dir, entry.clone(), &ext);
        let last = LastConnection {
            url: entry.url.clone(),
            oauth: false,
        };
        let conn = Connection {
            url: entry.url,
            profile: entry.profile,
            ..Default::default()
        };
        return Some((last, Some(conn).filter(|c| !c.url.is_empty())));
    }
    if !registry.launch_primary {
        return None;
    }
    let (url, oauth, profile) = match first {
        Some(c) => (c.url.as_str(), c.auth_mode == "oauth", c.profile.trim()),
        None => (DEFAULT_GATEWAY_URL, false, ""),
    };
    let url = normalize_base_url(url);
    let saved = store.load_connection(&url, oauth);
    let mut conn = saved.or_else(|| (!oauth).then(Connection::default));
    if let Some(c) = conn.as_mut() {
        c.url.clone_from(&url);
        c.profile = if profile.is_empty() {
            "default"
        } else {
            profile
        }
        .to_owned();
    }
    Some((LastConnection { url, oauth }, conn))
}

/// Records an opened machine. With "start on the primary machine" chosen,
/// opening another one leaves the primary alone.
pub(crate) fn sync_online(cs: &mut ConnectionStore, conn: &Connection) {
    if crate::ssh_machine::note_online(cs, conn) {
        return;
    }
    let keep = cs.launch_primary().then(|| cs.primary_id());
    sync_connection_store(cs, conn);
    let Some(keep) = keep.filter(|id| *id != cs.primary_id()) else {
        return;
    };
    let mut list = cs.list().to_vec();
    if keep == LOCAL_CONNECTION_ID || list.iter().any(|c| c.id == keep) {
        list.iter_mut().for_each(|c| c.is_primary = c.id == keep);
        let _ = cs.save_all(list);
    }
}

pub(crate) fn sync_active_session(dir: Option<&Path>, active: Option<(&str, &str, bool)>) {
    let raw = (!os_keychain_denied()).then(|| cred_dir(dir)).flatten();
    let Some(d) = raw.filter(|d| dir_ok_or_missing(d)) else {
        return;
    };
    let mut s = open_credential_store(Some(d.components().as_path().to_path_buf()));
    let _ = match active {
        Some((id, url, oa)) => s.set_active(id, &normalize_base_url(url), oa),
        None => s.clear_active(),
    };
}
