//! Saved SSH machines as gateway connections. Opening one gives it a loopback
//! address that leads through the tunnel; from there on it is dialed, shared by
//! windows and reconnected like every other machine.

use crate::globals::ProtocolClientGlobal;
use crate::live_project::live_project_glue::resolve_connection_id;
use crate::runtime::redact_display_url;
use crate::upstream::GatewayPortalUpstream;
use crate::upstream::connection_store::{
    ConnectionExtras, ConnectionStore, LOCAL_CONNECTION_ID, PendingConnectionApply,
    SavedConnection, atomic_write_0600, default_label,
};
use gpui::App;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{SystemTime, UNIX_EPOCH};
use wings_i18n::host_bridge as copy;
use wings_protocol::api::Connection;
use wings_protocol::ssh_remote::{
    Failure, Machine, SshSettings, SshTarget, is_ssh, machine_at, open,
};

const OWNER_FILE: &str = "ssh-owner-id";

/// Words for a failure, chosen by its kind.
pub(crate) fn failure_text(target: &SshTarget, f: &Failure) -> String {
    copy::ssh_failure(f.kind, &target.display(), &target.known_host(), &f.detail)
}

/// The SSH settings in `config.yaml` as they are now.
pub(crate) fn settings() -> SshSettings {
    static HOME: LazyLock<Option<PathBuf>> =
        LazyLock::new(wings_platform::hermes_home::resolve_desktop_hermes_home);
    let set = SshSettings::load(HOME.as_deref());
    let denied = wings_protocol::credentials::os_keychain_denied();
    let log = wings_platform::app_log::log_dir().filter(|_| !denied);
    for (key, log) in set.ignored.iter().zip(log.iter().cycle()) {
        let line = format!("[ssh] {}", copy::ssh_timeout_ignored(key));
        let _ = wings_platform::app_log::append_line_in(log, &line);
    }
    set
}

/// Marks what this install owns on other machines, so that a private server
/// left by a crash is found again and nobody else's is ever touched.
fn owner_id(dir: Option<&Path>, machine: &str) -> String {
    let fresh = || uuid_hex();
    let base = dir.map_or_else(fresh, |dir| {
        let path = dir.join(OWNER_FILE);
        let valid = |s: &String| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit());
        let saved = std::fs::read_to_string(&path).ok().filter(valid);
        saved.unwrap_or_else(|| {
            let id = fresh();
            let _ = atomic_write_0600(&path, id.as_bytes());
            id
        })
    });
    wings_protocol::ssh_remote::owner_for(&base, machine)
}
fn uuid_hex() -> String {
    wings_protocol::ssh_remote::owner_for(&format!("{:?}", SystemTime::now()), "install")
}

fn is_ssh_entry(e: &SavedConnection) -> bool {
    e.kind.trim().eq_ignore_ascii_case("ssh")
}

/// The loopback address of a saved SSH machine. Settings that `ssh` must not
/// see still give an address: dialing it then says what is wrong with them.
fn address(dir: Option<&Path>, e: &SavedConnection, ext: &ConnectionExtras) -> Option<String> {
    let text = |v: &Option<String>| v.clone().unwrap_or_default();
    let port = ext.ssh_port.map(u64::from);
    let (user, key) = (text(&ext.ssh_user), text(&ext.ssh_key_path));
    let hermes = text(&ext.ssh_remote_hermes_path);
    let target = SshTarget::new(&e.url, &user, port, &key, &hermes);
    let refused = target.as_ref().err().copied();
    let label = match e.label.trim() {
        "" => default_label("ssh", &e.url),
        label => label.to_owned(),
    };
    let machine = Machine {
        id: e.id.clone(),
        label,
        target: target.unwrap_or_default(),
        refused,
        profile: e.profile.clone(),
        owner: owner_id(dir, &e.id),
        text: failure_text,
        settings: Arc::new(settings),
    };
    open(machine).ok()
}

/// `entry` as a machine that can be dialed: an SSH one gets its address here,
/// every other one is returned as it is.
pub(crate) fn dialable(
    dir: Option<&Path>,
    entry: SavedConnection,
    ext: &ConnectionExtras,
) -> SavedConnection {
    if !is_ssh_entry(&entry) {
        return entry;
    }
    let url = address(dir, &entry, ext).unwrap_or_default();
    let (kind, auth_mode) = ("remote".to_owned(), "token".to_owned());
    SavedConnection {
        url,
        kind,
        auth_mode,
        ..entry
    }
}
/// The saved machine `id`, ready to dial, and the folder of the store.
pub(crate) fn saved(
    up: &GatewayPortalUpstream,
    id: &str,
) -> (Option<SavedConnection>, Option<PathBuf>) {
    up.with_store(|store| {
        let dir = store.dir().map(Path::to_path_buf);
        let entry = store.get(id);
        let ext = store.extras_for(id);
        (entry.map(|e| dialable(dir.as_deref(), e, &ext)), dir)
    })
}

/// Opens a saved SSH machine from Settings.
pub(crate) fn queue_apply(up: &GatewayPortalUpstream, e: &SavedConnection) {
    if wings_protocol::credentials::os_keychain_denied() {
        return;
    }
    let (Some(e), _) = saved(up, &e.id) else {
        return;
    };
    up.queue_connection_apply(PendingConnectionApply {
        url: e.url,
        mode: "ssh".into(),
        profile: e.profile,
        ..Default::default()
    });
}

/// The saved machine `conn` leads to.
pub(crate) fn connection_id(up: &GatewayPortalUpstream, conn: &Connection) -> String {
    if let Some((id, _)) = machine_at(&conn.url) {
        return id;
    }
    up.with_store(|store| resolve_connection_id(store, conn))
}
/// Renaming the machine on screen: an SSH one is only known by its id.
pub(crate) fn rename_id(asked: Option<String>, cx: &App) -> Option<String> {
    asked.or_else(|| {
        let client = &cx.try_global::<ProtocolClientGlobal>()?.0;
        Some(machine_at(client.gateway_url()?)?.0)
    })
}

/// What to show for `url` in an address field. The address of an SSH machine
/// means nothing to the user and changes with every start.
pub(crate) fn shown(url: &str) -> String {
    if is_ssh(url) {
        return String::new();
    }
    redact_display_url(url)
}
/// Where to remember `conn` as a gateway with an address; never an SSH one.
pub(crate) fn address_book(conn: &Connection) -> Option<PathBuf> {
    let denied = wings_protocol::credentials::os_keychain_denied()
        || wings_webview::guards::real_web_view_denied();
    if denied || is_ssh(&conn.url) {
        return None;
    }
    wings_platform::app_log::config_dir()
}

/// Remembers that `conn` was opened. Returns `true` for an SSH machine, which
/// has no address or token to store.
pub(crate) fn note_online(store: &mut ConnectionStore, conn: &Connection) -> bool {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    let now = since.map_or(1, |d| u64::try_from(d.as_millis()).unwrap_or(1));
    let Some((id, _)) = machine_at(&conn.url) else {
        // Only an SSH machine starts from this record; another one replaces it.
        if last_ssh(store).is_some() {
            let id = resolve_connection_id(store, conn);
            let known = store.set_last_used(&id, now).is_ok();
            let _ = known || store.set_last_used(LOCAL_CONNECTION_ID, now).is_ok();
        }
        return false;
    };
    let _ = store.set_last_used(&id, now);
    if !store.launch_primary() {
        let mut list = store.list().to_vec();
        if list.iter().any(|c| c.is_primary != (c.id == id)) {
            list.iter_mut().for_each(|c| c.is_primary = c.id == id);
            let _ = store.save_all(list);
        }
    }
    true
}
fn last_ssh(store: &mut ConnectionStore) -> Option<SavedConnection> {
    store.list();
    let id = store.last_used_id()?.to_owned();
    store.get(&id).filter(is_ssh_entry)
}

#[cfg(test)]
#[path = "ssh_machine_tests.rs"]
mod tests;
