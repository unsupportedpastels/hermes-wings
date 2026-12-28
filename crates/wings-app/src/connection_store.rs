//! Non-secret connection metadata (`connections.json`) and keychain token helpers.
//! Tokens are never written to disk in plaintext; when `!os_keychain_denied()`,
//! they are stored strictly via [`wings_protocol::credentials`] with keychain encryption on.

use super::bridge_ops::themes::{
    atomic_write_0600 as themes_write_0600, ensure_private_dir, has_ctrl, is_invalid_file_tail,
    is_real_dir, open_regular_readonly,
};
use crate::runtime::{open_credential_store, redact_display_url, sanitize_error_message};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use std::{fmt, fs, io, io::ErrorKind, io::Read};
use wings_protocol::credentials::{
    CREDENTIALS_FILE, CredentialStore, POLICY_FILE, TokenSaveError, normalize_base_url,
    os_keychain_denied, take_minted_grant,
};
use wings_webview::guards::real_web_view_denied;
pub const CONNECTIONS_FILE_NAME: &str = "connections.json";
pub const CONNECTIONS_SCHEMA_VERSION: u64 = 2;
pub const MAX_CONNECTIONS_BYTES: u64 = 256 * 1024;
pub const LOCAL_CONNECTION_ID: &str = "local";
pub const LOCAL_CONNECTION_LABEL: &str = "This device";
type Extras = BTreeMap<String, ConnectionExtras>;
fn is_real_file(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_file())
}
fn dir_ok_or_missing(dir: &Path) -> bool {
    let d = dir.components().as_path();
    d.is_absolute()
        && match fs::symlink_metadata(d) {
            Ok(m) => m.file_type().is_dir(),
            Err(e) => e.kind() == ErrorKind::NotFound,
        }
}
fn split_store_path(path: &Path) -> io::Result<(&Path, PathBuf)> {
    let (Some(name), Some(raw_p)) = (path.file_name(), path.parent()) else {
        return Err(bad(ErrorKind::InvalidInput, "invalid file path"));
    };
    let parent = raw_p.components().as_path();
    if is_invalid_file_tail(path) || !parent.is_absolute() {
        return Err(bad(ErrorKind::InvalidInput, "invalid file path"));
    }
    Ok((parent, parent.join(name)))
}
fn bad_ssh_tok(s: &str) -> bool {
    s.starts_with('-') || has_ctrl(s) || s.chars().any(char::is_whitespace)
}
/// Non-secret metadata for a saved gateway connection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SavedConnection {
    pub id: String,
    pub label: String,
    pub kind: String,
    pub url: String,
    pub auth_mode: String,
    pub oauth_connected: bool,
    pub profile: String,
    pub is_primary: bool,
}
/// Optional non-secret v2 metadata associated with a [`SavedConnection`] by `id`.
/// Kept beside [`SavedConnection`] so external struct literals stay compatible; never stores secrets.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConnectionExtras {
    pub ssh_user: Option<String>,
    pub ssh_port: Option<u16>,
    pub ssh_key_path: Option<String>,
    pub ssh_remote_hermes_path: Option<String>,
    pub cloud_org: Option<String>,
    pub portal_agent_id: Option<String>,
    pub last_used_at: Option<u64>,
    pub agent_exec: Option<bool>,
}
impl ConnectionExtras {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
    fn sanitize(self) -> Self {
        let tr = |o: Option<String>| o.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
        Self {
            ssh_user: tr(self.ssh_user),
            ssh_port: self.ssh_port.filter(|&p| p > 0),
            ssh_key_path: tr(self.ssh_key_path),
            ssh_remote_hermes_path: tr(self.ssh_remote_hermes_path),
            cloud_org: tr(self.cloud_org),
            portal_agent_id: tr(self.portal_agent_id),
            last_used_at: self.last_used_at.filter(|&t| t > 0),
            agent_exec: self.agent_exec.filter(|&b| b),
        }
    }
    fn write_disk_fields(&self, kind: &str, m: &mut Map<String, Value>) {
        put_opt(m, "sshUser", self.ssh_user.clone());
        put_opt(m, "sshPort", self.ssh_port);
        put_opt(m, "sshKeyPath", self.ssh_key_path.clone());
        let rhp = self.ssh_remote_hermes_path.clone();
        put_opt(m, "sshRemoteHermesPath", rhp);
        put_opt(m, "cloudOrg", self.cloud_org.clone());
        put_opt(m, "lastUsedAt", self.last_used_at);
        portal::write_kind_fields(self, kind, m);
    }
}
/// Full v2 snapshot loaded from or written to `connections.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StoredConnections {
    /// Open the primary machine at startup instead of the last connected one.
    pub launch_primary: bool,
    pub entries: Vec<SavedConnection>,
    pub extras: BTreeMap<String, ConnectionExtras>,
    pub last_used: Option<String>,
}
impl SavedConnection {
    /// Renders a non-secret `DesktopRegistryConnection` object (`headers` and tokens omitted).
    pub fn to_desktop_json(&self, extras: &ConnectionExtras) -> Value {
        let mut val = json!({ "id": self.id, "kind": self.kind, "label": self.label,
            "tokenSet": false, "tokenPreview": null, "headerNames": [] });
        if let Some(m) = val.as_object_mut() {
            if matches!(self.kind.as_str(), "remote" | "cloud") {
                m.insert("url".into(), self.url.clone().into());
                m.insert("authMode".into(), self.auth_mode.clone().into());
            } else if self.kind == "ssh" {
                m.insert("host".into(), self.url.clone().into());
            }
            let rp = (!self.profile.is_empty()).then(|| self.profile.clone());
            put_opt(m, "remoteProfile", rp);
            apply_registry_extras(&self.id, &self.kind, m, extras);
        }
        val
    }
    /// Parses a `DesktopRegistryConnection` JSON object into base metadata and extras.
    pub fn from_desktop_json(val: &Value) -> Option<(Self, ConnectionExtras)> {
        parse_conn(val.as_object()?, None)
    }
}
/// Queued connection update for `live_bridge` after apply, OAuth login, or `setPrimary`.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct PendingConnectionApply {
    pub url: String,
    pub token: String,
    pub oauth: bool,
    pub mode: String,
    pub profile: String,
}
impl fmt::Debug for PendingConnectionApply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let t = ["<redacted>", "<empty>"][usize::from(self.token.is_empty())];
        f.debug_struct("PendingConnectionApply")
            .field("url", &redact_display_url(&self.url))
            .field("token", &t)
            .field("oauth", &self.oauth)
            .field("mode", &self.mode)
            .field("profile", &self.profile)
            .finish()
    }
}
/// Persistence handle for `connections.json` (in-memory when `dir` is `None`).
#[derive(Clone, Debug, Default)]
pub struct ConnectionStore {
    dir: Option<PathBuf>,
    pub(super) data: StoredConnections,
    pub(super) loaded: bool,
    load_error: Option<(ErrorKind, String)>,
}
impl ConnectionStore {
    pub fn open_default() -> Self {
        Self::from_dir(default_dir())
    }
    pub fn with_dir(dir: PathBuf) -> Self {
        Self::from_dir(Some(dir))
    }
    fn from_dir(dir: Option<PathBuf>) -> Self {
        Self {
            dir,
            ..Self::default()
        }
    }
    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }
    pub fn load_error(&self) -> Option<&str> {
        self.load_error.as_ref().map(|(_, m)| m.as_str())
    }
    fn fail_load(&mut self, e: io::Error) {
        if !self.loaded {
            self.data = StoredConnections::default();
        }
        let m = format!("refusing to overwrite unreadable {CONNECTIONS_FILE_NAME}: {e}");
        self.load_error = Some((e.kind(), m));
    }
    fn check_writable(&self) -> io::Result<()> {
        self.load_error
            .as_ref()
            .map_or(Ok(()), |(k, m)| Err(bad(*k, m)))
    }
    pub fn list(&mut self) -> &[SavedConnection] {
        if let Some(d) = &self.dir {
            match load_registry_from(&d.join(CONNECTIONS_FILE_NAME)) {
                Ok(stored) => (self.data, self.load_error) = (stored, None),
                Err(e) => self.fail_load(e),
            }
        }
        self.loaded = true;
        &self.data.entries
    }
    pub fn save_all(&mut self, entries: Vec<SavedConnection>) -> io::Result<()> {
        let (ex, lu) = (self.data.extras.clone(), self.data.last_used.clone());
        self.save_all_with_extras(entries, ex, lu)
    }
    pub fn save_all_with_extras(
        &mut self,
        entries: Vec<SavedConnection>,
        extras: BTreeMap<String, ConnectionExtras>,
        last_used: Option<String>,
    ) -> io::Result<()> {
        let (entries, extras) = sanitize_with_extras(entries, extras);
        validate_agent_exec(&entries, &extras)?;
        let last_used = normalize_last_used(last_used, &entries, true);
        let stored = StoredConnections {
            launch_primary: self.data.launch_primary,
            entries,
            extras,
            last_used,
        };
        if let Some(d) = &self.dir {
            let p = d.join(CONNECTIONS_FILE_NAME);
            if self.load_error.is_none()
                && let Err(e) = load_registry_from(&p)
            {
                self.fail_load(e);
            }
            self.check_writable()?;
            save_registry_to(&p, &stored)?;
        }
        crate::device_consent::connections_changed(&self.data.entries, &stored.entries);
        (self.data, self.loaded) = (stored, true);
        Ok(())
    }
    pub fn extras_for(&self, id: &str) -> ConnectionExtras {
        self.data.extras.get(id).cloned().unwrap_or_default()
    }
    pub fn all_extras(&self) -> BTreeMap<String, ConnectionExtras> {
        self.data.extras.clone()
    }
    pub fn last_used_id(&self) -> Option<&str> {
        self.data.last_used.as_deref()
    }
    pub fn set_last_used(&mut self, id: &str, now_ms: u64) -> Result<(), String> {
        let list = self.list().to_vec();
        self.check_writable().map_err(|e| e.to_string())?;
        if id != LOCAL_CONNECTION_ID && !list.iter().any(|c| c.id == id) {
            return Err("Connection not found.".into());
        }
        let mut extras = self.data.extras.clone();
        if id != LOCAL_CONNECTION_ID {
            extras.entry(id.to_owned()).or_default().last_used_at = Some(now_ms.max(1));
        }
        self.save_all_with_extras(list, extras, Some(id.to_owned()))
            .map_err(|e| e.to_string())
    }
    pub fn get(&mut self, id: &str) -> Option<SavedConnection> {
        self.list().iter().find(|c| c.id == id).cloned()
    }
    pub fn primary(&mut self) -> Option<SavedConnection> {
        self.list().iter().find(|c| c.is_primary).cloned()
    }
    pub fn primary_id(&mut self) -> String {
        self.primary()
            .map_or_else(|| LOCAL_CONNECTION_ID.to_owned(), |c| c.id)
    }
}
/// Default config directory for `connections.json`, or `None` under isolation guards.
pub fn default_dir() -> Option<PathBuf> {
    let ok = !real_web_view_denied() && !os_keychain_denied();
    ok.then(wings_platform::app_log::config_dir).flatten()
}
fn bad(kind: ErrorKind, msg: &str) -> io::Error {
    io::Error::new(kind, msg)
}
/// Loads saved connections from `path`, refusing symlinks, non-regular files, and oversized files.
pub fn load_from(path: &Path) -> io::Result<Vec<SavedConnection>> {
    load_registry_from(path).map(|s| s.entries)
}
/// Loads the full v1/v2 registry snapshot from `path` with the same symlink/size checks.
pub fn load_registry_from(path: &Path) -> io::Result<StoredConnections> {
    let (parent, dest) = split_store_path(path)?;
    if !is_real_dir(parent) {
        return if dir_ok_or_missing(parent) {
            Ok(StoredConnections::default())
        } else {
            Err(bad(ErrorKind::InvalidInput, "not a regular directory"))
        };
    }
    let (file, len) = match open_regular_readonly(&dest) {
        Ok(pair) => pair,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(StoredConnections::default()),
        Err(e) => return Err(e),
    };
    if len > MAX_CONNECTIONS_BYTES {
        return Err(bad(ErrorKind::InvalidInput, "not a valid regular file"));
    }
    let mut buf = Vec::new();
    file.take(MAX_CONNECTIONS_BYTES + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > MAX_CONNECTIONS_BYTES {
        return Err(bad(ErrorKind::InvalidData, "file exceeds size limit"));
    }
    let root: Value =
        serde_json::from_slice(&buf).map_err(|e| io::Error::new(ErrorKind::InvalidData, e))?;
    if let Some(v) = root.get("version")
        && !matches!(v.as_u64(), Some(1 | CONNECTIONS_SCHEMA_VERSION))
    {
        return Err(bad(ErrorKind::InvalidData, "unsupported schema version"));
    }
    let Some(items) = root.get("connections").and_then(Value::as_array) else {
        return Ok(StoredConnections::default());
    };
    let hint = root.get("primary").and_then(Value::as_str).map(str::trim);
    let raw_last = root.get("lastUsed").or_else(|| root.get("last_used"));
    let raw_last = raw_last.and_then(Value::as_str).map(str::to_owned);
    let mut raw_entries = Vec::with_capacity(items.len());
    let mut raw_extras = BTreeMap::new();
    for (conn, ext) in items
        .iter()
        .filter_map(|v| parse_conn(v.as_object()?, hint))
    {
        if !ext.is_empty() {
            raw_extras.entry(conn.id.clone()).or_insert(ext);
        }
        raw_entries.push(conn);
    }
    let (entries, extras) = sanitize_with_extras(raw_entries, raw_extras);
    let last_used = normalize_last_used(raw_last, &entries, false);
    Ok(StoredConnections {
        launch_primary: root.get("launchMode").and_then(Value::as_str) == Some("primary"),
        entries,
        extras,
        last_used,
    })
}
/// Atomically writes non-secret connection metadata to `path` (`0o600` on Unix), refusing symlinks.
pub fn save_to(path: &Path, entries: &[SavedConnection]) -> io::Result<()> {
    let s = StoredConnections {
        entries: entries.to_vec(),
        ..Default::default()
    };
    save_registry_to(path, &s)
}
/// Atomically writes a v2 registry snapshot (`version: 2`, `0o600`, no tokens/headers/symlinks).
pub fn save_registry_to(path: &Path, stored: &StoredConnections) -> io::Result<()> {
    validate_agent_exec(&stored.entries, &stored.extras)?;
    let es = &stored.entries;
    let p = es.iter().find(|c| c.is_primary);
    let primary = p.map_or(LOCAL_CONNECTION_ID, |c| &c.id);
    let rows: Vec<Value> = es.iter().map(|c| {
            let mut row = json!({ "id": c.id, "label": c.label, "kind": c.kind,
                "url": clean_url(&c.kind, &c.url), "auth_mode": c.auth_mode,
                "oauth_connected": c.oauth_connected, "profile": c.profile, "primary": c.is_primary });
            if let (Some(m), Some(ext)) = (row.as_object_mut(), stored.extras.get(&c.id)) {
                ext.write_disk_fields(&c.kind, m);
            }
            row
        })
        .collect();
    let mut doc =
        json!({ "version": CONNECTIONS_SCHEMA_VERSION, "primary": primary, "connections": rows });
    if let Some(m) = doc.as_object_mut() {
        let mode = stored.launch_primary.then(|| "primary".to_owned());
        put_opt(m, "launchMode", mode);
        put_opt(m, "lastUsed", stored.last_used.clone());
    }
    let body =
        serde_json::to_vec_pretty(&doc).map_err(|e| io::Error::new(ErrorKind::InvalidData, e))?;
    if body.len() as u64 > MAX_CONNECTIONS_BYTES {
        return Err(bad(ErrorKind::InvalidData, "too large"));
    }
    atomic_write_0600(path, &body)
}
pub(crate) fn atomic_write_0600(path: &Path, body: &[u8]) -> io::Result<()> {
    let (parent, dest) = split_store_path(path)?;
    ensure_private_dir(parent).map_err(|m| bad(ErrorKind::InvalidInput, &m))?;
    themes_write_0600(&dest, body)
}
fn put_opt<T: Into<Value>>(m: &mut Map<String, Value>, k: &str, v: Option<T>) {
    if let Some(val) = v {
        m.insert(k.into(), val.into());
    }
}
pub(crate) fn opt_str<'a>(o: &'a Map<String, Value>, k: &str) -> Option<&'a str> {
    o.get(k)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}
fn first_str<'a>(o: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .filter(|k| !k.is_empty())
        .find_map(|k| opt_str(o, k))
}
fn first_port(o: &Map<String, Value>, keys: &[&str]) -> Option<u16> {
    keys.iter().filter(|k| !k.is_empty()).find_map(|k| {
        o.get(*k)
            .and_then(Value::as_u64)
            .and_then(|n| u16::try_from(n).ok())
            .filter(|&p| p > 0)
    })
}
fn parse_conn(
    o: &Map<String, Value>,
    hint: Option<&str>,
) -> Option<(SavedConnection, ConnectionExtras)> {
    let fs = |ks: &[&str]| first_str(o, ks).map(str::to_owned);
    let gb = |k: &str| o.get(k).and_then(Value::as_bool);
    let mut c = SavedConnection::default();
    let id = opt_str(o, "id")
        .filter(|i| *i != LOCAL_CONNECTION_ID)?
        .to_owned();
    let kind = normalize_kind(opt_str(o, "kind").unwrap_or("remote"));
    let uk = [["url", ""], ["url", "host"]][usize::from(kind == "ssh")];
    let url = clean_url(&kind, first_str(o, &uk).unwrap_or(""));
    let auth = normalize_auth_mode(&kind, first_str(o, &["auth_mode", "authMode"]));
    let oc = gb("oauth_connected").or_else(|| gb("oauthConnected")) == Some(true);
    let pri = gb("primary")
        .or_else(|| gb("is_primary"))
        .unwrap_or(hint == Some(&id));
    let lbl = opt_str(o, "label").map_or_else(|| default_label(&kind, &url), str::to_owned);
    (c.id, c.label, c.kind, c.url) = (id, lbl, kind, url);
    c.profile = fs(&["profile", "remoteProfile"]).unwrap_or_default();
    (c.oauth_connected, c.auth_mode, c.is_primary) = (oc && auth == "oauth", auth, pri);
    let mut e = ConnectionExtras::default();
    let lu = o.get("lastUsedAt").or_else(|| o.get("last_used_at"));
    e.ssh_user = fs(&["sshUser", "ssh_user", "user"]);
    e.ssh_port = first_port(o, &["sshPort", "ssh_port", "port"]);
    e.ssh_key_path = fs(&["sshKeyPath", "ssh_key_path", "keyPath"]);
    let rk = [
        "sshRemoteHermesPath",
        "ssh_remote_hermes_path",
        "remoteHermesPath",
    ];
    (e.ssh_remote_hermes_path, e.cloud_org) = (fs(&rk), fs(&["cloudOrg", "cloud_org", "org"]));
    e.portal_agent_id = portal::parse_portal_agent_id(&c.kind, o);
    e.last_used_at = lu.and_then(Value::as_u64).filter(|&t| t > 0);
    if c.kind == "ssh" {
        if bad_ssh_tok(&c.url) {
            return None;
        }
        e.ssh_user = e.ssh_user.filter(|s| !bad_ssh_tok(s));
        e.ssh_key_path = e.ssh_key_path.filter(|s| !has_ctrl(s));
        e.ssh_remote_hermes_path = e.ssh_remote_hermes_path.filter(|s| !has_ctrl(s));
        if reserved_agent_exec_err(&c.id).is_none() {
            e.agent_exec = gb("agentExec").or_else(|| gb("agent_exec")).filter(|&b| b);
        }
    }
    Some((c, e.sanitize()))
}
fn reserved_agent_exec_err(id: &str) -> Option<&'static str> {
    match id.trim().to_ascii_lowercase().as_str() {
        "agent" => Some("The machine id \"agent\" is reserved; pick another label."),
        "user" => Some("The machine id \"user\" is reserved; pick another label."),
        _ => None,
    }
}
fn validate_agent_exec(es: &[SavedConnection], ex: &Extras) -> io::Result<()> {
    for c in es
        .iter()
        .filter(|c| c.kind.trim().eq_ignore_ascii_case("ssh"))
    {
        if bad_ssh_tok(c.url.trim()) {
            return Err(bad(ErrorKind::InvalidInput, "Invalid SSH host."));
        }
        if let Some(e) = ex.get(&c.id) {
            if e.agent_exec == Some(true)
                && let Some(m) = reserved_agent_exec_err(&c.id)
            {
                return Err(bad(ErrorKind::InvalidInput, m));
            }
            let ok = e.ssh_user.as_deref().is_none_or(|s| !bad_ssh_tok(s.trim()))
                && e.ssh_key_path.as_deref().is_none_or(|s| !has_ctrl(s))
                && e.ssh_remote_hermes_path
                    .as_deref()
                    .is_none_or(|s| !has_ctrl(s));
            if !ok {
                return Err(bad(ErrorKind::InvalidInput, "Invalid SSH configuration."));
            }
        }
    }
    Ok(())
}
fn clean_url(kind: &str, raw: &str) -> String {
    let t = raw.trim();
    if t.is_empty() {
        String::new()
    } else if matches!(kind, "remote" | "cloud") {
        normalize_base_url(&redact_display_url(t))
    } else {
        t.to_owned()
    }
}
fn sanitize_with_extras(
    entries: Vec<SavedConnection>,
    mut extras: BTreeMap<String, ConnectionExtras>,
) -> (Vec<SavedConnection>, BTreeMap<String, ConnectionExtras>) {
    let mut out: Vec<SavedConnection> = Vec::with_capacity(entries.len());
    let mut out_ext = BTreeMap::new();
    let mut seen_primary = false;
    for mut c in entries {
        let orig_id = c.id.clone();
        c.id = c.id.trim().to_owned();
        if c.id.is_empty() || c.id == LOCAL_CONNECTION_ID || out.iter().any(|e| e.id == c.id) {
            continue;
        }
        c.kind = normalize_kind(&c.kind);
        c.url = clean_url(&c.kind, &c.url);
        c.label = c.label.trim().to_owned();
        if c.label.is_empty() {
            c.label = default_label(&c.kind, &c.url);
        }
        c.auth_mode = normalize_auth_mode(&c.kind, Some(&c.auth_mode));
        c.oauth_connected = c.oauth_connected && c.auth_mode == "oauth";
        c.profile = c.profile.trim().to_owned();
        if c.is_primary {
            c.is_primary = !seen_primary;
            seen_primary = true;
        }
        if let Some(mut ext) = extras
            .remove(&orig_id)
            .or_else(|| extras.remove(&c.id))
            .map(ConnectionExtras::sanitize)
        {
            portal::strip_foreign_kind(&mut ext, &c.kind);
            if !ext.is_empty() {
                out_ext.insert(c.id.clone(), ext);
            }
        }
        out.push(c);
    }
    (out, out_ext)
}
fn normalize_last_used(
    raw: Option<String>,
    entries: &[SavedConnection],
    retarget_local: bool,
) -> Option<String> {
    let t = raw.as_deref().map(str::trim).filter(|s| !s.is_empty())?;
    if t == LOCAL_CONNECTION_ID || entries.iter().any(|c| c.id == t) {
        Some(t.to_owned())
    } else {
        retarget_local.then(|| LOCAL_CONNECTION_ID.to_owned())
    }
}
pub(crate) fn merge_extras(
    o: &Map<String, Value>,
    prev: Option<&ConnectionExtras>,
    same_kind: bool,
    reg: bool,
) -> ConnectionExtras {
    let mut e = if same_kind {
        prev.cloned().unwrap_or_default()
    } else {
        ConnectionExtras::default()
    };
    e.last_used_at = prev.and_then(|p| p.last_used_at);
    let set_s = |slot: &mut Option<String>, rk: &str, ck: &str| {
        let ks = if reg { [rk, ck] } else { [ck, ""] };
        if ks.iter().any(|k| !k.is_empty() && o.contains_key(*k)) {
            *slot = first_str(o, &ks).map(str::to_owned);
        }
    };
    set_s(&mut e.ssh_user, "user", "sshUser");
    set_s(&mut e.ssh_key_path, "keyPath", "sshKeyPath");
    let rhp = &mut e.ssh_remote_hermes_path;
    set_s(rhp, "remoteHermesPath", "sshRemoteHermesPath");
    set_s(&mut e.cloud_org, "org", "cloudOrg");
    let pk = [["sshPort", ""], ["port", "sshPort"]][usize::from(reg)];
    if pk.iter().any(|k| !k.is_empty() && o.contains_key(*k)) {
        e.ssh_port = first_port(o, &pk);
    }
    if reg && o.contains_key("agentExec") {
        e.agent_exec = o.get("agentExec").and_then(Value::as_bool).filter(|&b| b);
    }
    e.sanitize()
}
pub(crate) fn apply_registry_extras(
    id: &str,
    kind: &str,
    m: &mut Map<String, Value>,
    ext: &ConnectionExtras,
) {
    if kind == "ssh" {
        put_opt(m, "user", ext.ssh_user.clone());
        put_opt(m, "port", ext.ssh_port);
        put_opt(m, "keyPath", ext.ssh_key_path.clone());
        put_opt(m, "remoteHermesPath", ext.ssh_remote_hermes_path.clone());
        let ok = reserved_agent_exec_err(id).is_none();
        put_opt(m, "agentExec", ext.agent_exec.filter(|&b| b && ok));
    } else if kind == "cloud" {
        put_opt(m, "org", ext.cloud_org.clone());
        put_opt(m, "portalAgentId", ext.portal_agent_id.clone());
    }
}
pub(crate) fn now_epoch_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(1, |d| {
        u64::try_from(d.as_millis()).unwrap_or(u64::MAX).max(1)
    })
}
pub(crate) fn normalize_kind(raw: &str) -> String {
    let s = raw.trim().to_ascii_lowercase();
    let ok = matches!(s.as_str(), "local" | "cloud" | "ssh");
    if ok { s } else { "remote".into() }
}
pub(crate) fn normalize_auth_mode(kind: &str, raw: Option<&str>) -> String {
    let is_oauth = kind == "cloud" || raw.is_some_and(|s| s.trim().eq_ignore_ascii_case("oauth"));
    if is_oauth { "oauth" } else { "token" }.to_owned()
}
pub(crate) fn default_label(kind: &str, url: &str) -> String {
    match kind {
        "local" => LOCAL_CONNECTION_LABEL.to_owned(),
        _ if !url.is_empty() => url.to_owned(),
        "cloud" => "Hermes Cloud".to_owned(),
        "ssh" => "SSH gateway".to_owned(),
        _ => "Remote gateway".to_owned(),
    }
}
pub(crate) fn unique_connection_id(seed: &str, existing: &[SavedConnection]) -> String {
    let mut base = String::new();
    for ch in seed.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            base.push(ch.to_ascii_lowercase());
        } else if !base.is_empty() && !base.ends_with('-') {
            base.push('-');
        }
        if base.len() >= 40 {
            break;
        }
    }
    let trimmed = base.trim_end_matches('-');
    let blank = trimmed.is_empty() || trimmed == LOCAL_CONNECTION_ID;
    let stem = if blank { "remote" } else { trimmed };
    if !existing.iter().any(|c| c.id == stem) {
        return stem.to_owned();
    }
    (2u32..)
        .map(|n| format!("{stem}-{n}"))
        .find(|cand| !existing.iter().any(|c| c.id == *cand))
        .unwrap_or_else(|| format!("{stem}-entry"))
}
pub(crate) fn token_preview(raw: Option<&str>) -> Option<String> {
    let val = raw.filter(|s| !s.is_empty())?;
    let n = val.chars().count();
    if n <= 8 {
        Some("set".into())
    } else {
        let tail: String = val.chars().skip(n - 6).collect();
        Some(format!("...{tail}"))
    }
}
fn cred_dir(dir: Option<&Path>) -> Option<PathBuf> {
    dir.map(Path::to_path_buf)
        .or_else(wings_platform::app_log::config_dir)
}
fn http_base(url: &str) -> Result<String, String> {
    let b = normalize_base_url(&redact_display_url(url));
    let ok = !has_ctrl(url)
        && !has_ctrl(&b)
        && (b.starts_with("https://") && b.len() > 8 || b.starts_with("http://") && b.len() > 7);
    ok.then_some(b)
        .ok_or_else(|| "Enter a valid http(s) gateway URL.".into())
}
pub(crate) fn ensure_store_policy(dir: &Path) -> Result<PathBuf, String> {
    const ERR: &str = "Could not initialize secure credential storage policy.";
    let norm = dir.components().as_path();
    if !dir_ok_or_missing(norm) {
        return Err(ERR.into());
    }
    let pol = norm.join(POLICY_FILE);
    match fs::symlink_metadata(&pol) {
        Ok(m) if m.file_type().is_file() => Ok(norm.to_path_buf()),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            atomic_write_0600(&pol, br#"{"on":true,"migrated":true}"#).map_err(|_| ERR)?;
            Ok(norm.to_path_buf())
        }
        _ => Err(ERR.into()),
    }
}
pub(crate) fn has_token_files(dir: &Path, need_policy: bool) -> bool {
    let d = dir.components().as_path();
    is_real_dir(d)
        && is_real_file(&d.join(CREDENTIALS_FILE))
        && (!need_policy || is_real_file(&d.join(POLICY_FILE)))
}
/// Stores `token` in the OS keychain (default dir). No-op when `os_keychain_denied()`.
pub fn store_token(url: &str, oauth: bool, token: &str) -> Result<(), String> {
    store_token_in(None, url, oauth, token)
}
pub(crate) fn store_token_in(d: Option<&Path>, u: &str, oa: bool, tok: &str) -> Result<(), String> {
    crate::connect_card::flush_pending_persists();
    if os_keychain_denied() || tok.trim().is_empty() {
        return Ok(());
    }
    let base = http_base(u)?;
    let dir = ensure_store_policy(&cred_dir(d).ok_or("Config directory unavailable.")?)?;
    store_token_with_store(&mut open_credential_store(Some(dir)), &base, oa, tok)
}
pub(crate) fn store_token_with_store(
    s: &mut CredentialStore,
    url: &str,
    oauth: bool,
    tok: &str,
) -> Result<(), String> {
    let base = http_base(url)?;
    let san = |e: String| sanitize_error_message(&e, &[tok]);
    if !s.policy().on {
        s.set_keychain_encryption(true).map_err(&san)?;
    }
    if oauth {
        let g = take_minted_grant(&base, tok);
        return s.save_oauth(&base, g).map_err(&san);
    }
    s.save_session_token_checked(&base, tok, false)
        .map(|_| ())
        .map_err(|e| match e {
            TokenSaveError::SecureStorageUnavailable => {
                "OS keychain unavailable; refusing plaintext storage.".into()
            }
            TokenSaveError::Other(m) | TokenSaveError::PersistAfterKeychain(m) => san(m),
        })
}
/// Loads a keychain-stored token (default dir). Returns `None` when `os_keychain_denied()`.
pub fn load_token(url: &str, oauth: bool) -> Option<String> {
    load_token_in(None, url, oauth)
}
fn token_target(dir: Option<&Path>, url: &str) -> Option<(PathBuf, String)> {
    let base = (!os_keychain_denied()).then(|| normalize_base_url(url))?;
    (!base.is_empty()).then(|| cred_dir(dir).map(|d| (d, base)))?
}
pub(crate) fn load_token_in(dir: Option<&Path>, url: &str, oauth: bool) -> Option<String> {
    let (d, base) = token_target(dir, url).filter(|(d, _)| has_token_files(d, true))?;
    let n = d.components().as_path().to_path_buf();
    load_token_with_store(&open_credential_store(Some(n)), &base, oauth)
}
pub(crate) fn load_token_with_store(s: &CredentialStore, url: &str, oauth: bool) -> Option<String> {
    let b = s.policy().on.then(|| normalize_base_url(url))?;
    let t = match (!b.is_empty(), oauth) {
        (true, true) => s.load_oauth(&b).map(|t| t.access_token),
        (true, false) => s.load_session_token(&b),
        _ => None,
    };
    t.filter(|v| !v.is_empty())
}
/// Deletes a keychain-stored token (default dir). No-op when `os_keychain_denied()`.
pub fn delete_token(url: &str, oauth: bool) {
    delete_token_in(None, url, oauth);
}
pub(crate) fn delete_token_in(dir: Option<&Path>, url: &str, oauth: bool) {
    wings_platform::services::signed_out(url);
    crate::connect_card::flush_pending_persists();
    if let Some((d, base)) = token_target(dir, url) {
        let _ =
            (!has_token_files(&d, false)).then(|| CredentialStore::ephemeral().clear_url(&base));
        if has_token_files(&d, false) {
            let mut s = open_credential_store(Some(d.components().as_path().to_path_buf()));
            let _ = match oauth {
                true => s.clear_oauth(&base),
                false => s.clear_url(&base),
            };
        }
    }
}
pub(crate) fn find_config(list: &[SavedConnection], profile: &str) -> Option<SavedConnection> {
    let mut it = list.iter();
    if !profile.is_empty() {
        return it.find(|c| c.profile == profile).cloned();
    }
    it.find(|c| c.is_primary && c.profile.is_empty())
        .or_else(|| list.iter().find(|c| c.is_primary))
        .cloned()
}
pub(crate) fn host_label(url: &str, kind: &str) -> String {
    let red = redact_display_url(url);
    let rest = red.split_once("://").map_or(red.as_str(), |(_, r)| r);
    let host = rest.split('/').next().unwrap_or("").trim();
    if host.is_empty() {
        return default_label(kind, &red);
    }
    host.to_owned()
}
pub(crate) fn safe_url(raw: &str) -> String {
    let t = raw.trim();
    if t.is_empty() {
        return String::new();
    }
    redact_display_url(t).trim_end_matches('/').to_owned()
}
#[path = "connection_store_launch.rs"]
mod launch;
#[path = "connection_store_portal.rs"]
mod portal;
pub(crate) use launch::{chosen_at_launch, restore_at_launch, sync_active_session, sync_online};
pub(crate) use portal::merge_saved_extras;
#[cfg(test)]
#[path = "connection_store_tests.rs"]
mod tests;
