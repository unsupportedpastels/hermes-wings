//! Persistent remote authentication credentials and secret storage policy.
//! Mirrors Hermes Desktop's `native-token-store.ts`, `native-oauth.ts`, and `secret-storage-policy.ts`.

#[cfg(test)]
mod audit_tests;
mod cloud_renew;
mod crypto;
mod early;
mod native_login;
mod runtime;
mod store;
pub(crate) use store::{atomic_write_0600, read_regular_in_dir};
#[cfg(test)]
mod tests;

pub use cloud_renew::{CloudRenewer, set_cloud_renewer};
pub use crypto::{
    CryptoBackend, RecordingKeychain, deny_os_keychain, guard_os_keychain, mock_keychain_calls_for,
    os_keychain_denied, set_default_keychain,
};
pub use early::EarlyKeychain;
pub use native_login::revoke_native_login;
pub(crate) use native_login::{login_id_header, name_login};
pub use runtime::{
    RefreshError, cache_minted_grant, clear_runtime_record, ensure_fresh_bearer,
    refresh_native_token_async, runtime_headers, runtime_oauth, set_runtime_store_dir,
    sync_runtime_record, take_minted_grant,
};
pub(crate) use runtime::{oauth_account, same_account};
pub use store::{CredentialStore, SaveFailure, TokenSaveError, TokenStorage};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::ffi::OsStr;
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use url::Url;

pub const POLICY_FILE: &str = "secure-token-storage.json";
pub const CREDENTIALS_FILE: &str = "credentials.json";
pub const ACTIVE_SESSION_FILE: &str = "active-session.json";
const REFRESH_SKEW_SECS: i64 = 60;
/// How long a token that was just issued is used before it is refreshed again.
const MIN_TOKEN_USE_SECS: i64 = 300;
pub(super) const REFRESH_TIMEOUT: Duration = Duration::from_secs(15);
/// Service name used by platform keychain backends (`wings-platform::keychain`).
pub const KEYCHAIN_SERVICE: &str = "hermes-wings";

/// Normalized native OAuth token set (camelCase on disk, matching Desktop's `NativeTokenSet`).
#[derive(Clone, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeTokenSet {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: String,
    #[serde(default)]
    pub expires_at: i64,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub user_id: String,
    /// The gateway's name for this sign-in. Empty on gateways that do not send one.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub login_id: String,
}

impl fmt::Debug for NativeTokenSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeTokenSet")
            .field("access_token", &"<redacted>")
            .field("refresh_token", &"<redacted>")
            .field("expires_at", &self.expires_at)
            .field("provider", &self.provider)
            .field("user_id", &self.user_id)
            .finish()
    }
}

pub(super) fn is_valid_token(token: &str) -> bool {
    !token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic())
}

const CONFIG_FOLDER: &str = "hermes-wings";

fn has_parent_dir_component(path: &Path, windows: bool) -> bool {
    // On Windows verbatim (`\\?\`) paths, `Path::components()` yields `..` as
    // `Component::Normal("..")` and does not split on `/`.
    path.components().any(|c| {
        matches!(c, Component::ParentDir)
            || (windows && matches!(c, Component::Normal(s) if s == ".."))
    }) || (windows
        && path
            .as_os_str()
            .as_encoded_bytes()
            .split(|&b| matches!(b, b'/' | b'\\'))
            .any(|seg| seg == b".."))
}

pub(super) fn validate_config_root(raw: Option<&OsStr>) -> Option<PathBuf> {
    let raw = raw.filter(|v| !v.is_empty())?;
    let path = PathBuf::from(raw);
    if !path.is_absolute() || has_parent_dir_component(&path, cfg!(windows)) {
        return None;
    }
    Some(path)
}

#[cfg(any(windows, test))]
fn windows_config_dir_with(
    appdata: Option<&OsStr>,
    fallback: impl FnOnce() -> Option<PathBuf>,
) -> Option<PathBuf> {
    if let Some(dir) = validate_config_root(appdata) {
        return Some(dir.join(CONFIG_FOLDER));
    }
    let dir = fallback();
    validate_config_root(dir.as_deref().map(Path::as_os_str)).map(|p| p.join(CONFIG_FOLDER))
}

#[cfg(unix)]
pub(super) fn default_config_dir_with(
    macos: bool,
    get_var: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    // Do not fall back to `getpwuid_r` when `HOME` is unset or empty.
    if !macos
        && let Some(xdg) = get_var("XDG_CONFIG_HOME")
        && let Some(dir) = validate_config_root(Some(xdg.as_os_str()))
    {
        return Some(dir.join(CONFIG_FOLDER));
    }
    let home = get_var("HOME");
    let home = validate_config_root(home.as_deref())?;
    let base = if macos {
        home.join("Library/Application Support")
    } else {
        home.join(".config")
    };
    Some(base.join(CONFIG_FOLDER))
}

/// Default per-user `hermes-wings` configuration directory used by
/// [`CredentialStore::open_default`].
pub fn default_config_dir() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        default_config_dir_with(cfg!(target_os = "macos"), |name| std::env::var_os(name))
    }
    #[cfg(windows)]
    {
        windows_config_dir_with(std::env::var_os("APPDATA").as_deref(), dirs::config_dir)
    }
    #[cfg(all(not(unix), not(windows)))]
    {
        let dir = dirs::config_dir();
        validate_config_root(dir.as_deref().map(Path::as_os_str)).map(|p| p.join(CONFIG_FOLDER))
    }
}

#[cfg(test)]
pub(super) struct StoreDirGuard(std::sync::MutexGuard<'static, ()>);

#[cfg(test)]
impl StoreDirGuard {
    pub(super) fn set(dir: Option<PathBuf>) -> Self {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_runtime_store_dir(dir);
        Self(guard)
    }
}

#[cfg(test)]
impl Drop for StoreDirGuard {
    fn drop(&mut self) {
        set_runtime_store_dir(None);
        let _ = &self.0;
    }
}

#[cfg(test)]
pub(super) struct TempPath(pub(super) PathBuf);

#[cfg(test)]
impl TempPath {
    pub(super) fn new(prefix: &str) -> Self {
        Self(std::env::temp_dir().join(format!("wings-{prefix}-{}", uuid::Uuid::new_v4())))
    }
}

#[cfg(test)]
impl Drop for TempPath {
    fn drop(&mut self) {
        if std::fs::symlink_metadata(&self.0).is_ok_and(|m| m.file_type().is_dir()) {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
            }
            let _ = std::fs::remove_dir_all(&self.0);
        } else {
            let _ = std::fs::remove_file(&self.0);
        }
    }
}

impl NativeTokenSet {
    /// Parse a gateway `/auth/native/token` or `/auth/native/refresh` snake_case JSON body.
    pub fn from_gateway_response(body: &Value) -> Result<Self, String> {
        let access_token = body["access_token"]
            .as_str()
            .filter(|s| is_valid_token(s))
            .ok_or_else(|| "Gateway token response missing access_token".to_owned())?
            .to_owned();
        let refresh_token = body["refresh_token"]
            .as_str()
            .filter(|s| s.is_empty() || is_valid_token(s))
            .unwrap_or_default()
            .to_owned();
        let expires_at = if let Some(at) = body["expires_at"].as_i64().filter(|&v| v > 0) {
            at
        } else if let Some(at) = body["expires_at"]
            .as_f64()
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            at as i64
        } else if let Some(secs) = body["expires_in"].as_i64().filter(|&v| v > 0) {
            now_unix_secs().saturating_add(secs)
        } else {
            0
        };
        let provider = body["provider"].as_str().unwrap_or_default().to_owned();
        let user_id = body["user_id"].as_str().unwrap_or_default().to_owned();
        let login_id = body["login_id"]
            .as_str()
            .filter(|s| is_valid_token(s))
            .unwrap_or_default()
            .to_owned();
        Ok(Self {
            access_token,
            refresh_token,
            expires_at,
            provider,
            user_id,
            login_id,
        })
    }

    /// Keeps a token that was issued just now usable when this computer's clock runs ahead of
    /// the gateway's. By that clock it has expired already, so every request would refresh it
    /// again. A token that really expires sooner is refreshed when the gateway rejects it.
    pub(super) fn trust_as_issued_at(&mut self, now_secs: i64) {
        if self.expires_at > 0 {
            let soonest = now_secs.saturating_add(REFRESH_SKEW_SECS + MIN_TOKEN_USE_SECS);
            self.expires_at = self.expires_at.max(soonest);
        }
    }

    pub fn needs_refresh(&self, now_secs: i64) -> bool {
        token_needs_refresh(self.expires_at, now_secs)
    }
}

pub fn token_needs_refresh(expires_at: i64, now_secs: i64) -> bool {
    if expires_at <= 0 {
        // Unknown expiry ⇒ treat as needing refresh so we validate before use.
        return true;
    }
    now_secs >= expires_at.saturating_sub(REFRESH_SKEW_SECS)
}

pub fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn normalize_base_url(raw: &str) -> String {
    let trimmed = raw.trim();
    match Url::parse(trimmed) {
        Ok(mut u) => {
            let _ = u.set_username("");
            let _ = u.set_password(None);
            u.set_query(None);
            u.set_fragment(None);
            u.as_str().trim_end_matches('/').to_owned()
        }
        Err(_) => trimmed.trim_end_matches('/').to_owned(),
    }
}

/// Opt-in OS keychain encryption policy (mirrors Desktop's `SecretStoragePolicy`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct SecretStoragePolicy {
    #[serde(default)]
    pub on: bool,
    #[serde(default)]
    pub migrated: bool,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct StoredEnvelope {
    pub encoding: String,
    pub value: String,
}

impl fmt::Debug for StoredEnvelope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredEnvelope")
            .field("encoding", &self.encoding)
            .field("value", &"<redacted>")
            .finish()
    }
}

#[derive(Clone, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth: Option<NativeTokenSet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_token: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<(String, String)>,
}

impl fmt::Debug for StoredRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let headers: Vec<(&str, &str)> = self
            .headers
            .iter()
            .map(|(k, _)| (k.as_str(), "<redacted>"))
            .collect();
        f.debug_struct("StoredRecord")
            .field("oauth", &self.oauth)
            .field(
                "session_token",
                &self.session_token.as_ref().map(|_| "<redacted>"),
            )
            .field("headers", &headers)
            .finish()
    }
}

/// Saved state for one URL, see [`CredentialStore::snapshot`]. Holds
/// secrets, so it has no `Debug` and is never logged.
pub struct RecordSnapshot {
    pub(super) base: String,
    pub(super) envelope: Option<StoredEnvelope>,
    pub(super) record: Option<StoredRecord>,
    pub(super) runtime_token: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveSession {
    pub id: String,
    pub url: String,
    pub oauth: bool,
}

/// Stable truncated SHA-256 keychain account identifier for a normalized base URL.
pub fn account_key(base_url: &str) -> String {
    let digest = Sha256::digest(base_url.as_bytes());
    let mut hex = String::with_capacity(32);
    for b in &digest[..16] {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

#[cfg(test)]
mod debug_tests {
    use super::*;

    #[test]
    fn debug_redacts_secrets_and_preserves_metadata() {
        let tokens = NativeTokenSet {
            access_token: "raw-access-value-9182".into(),
            refresh_token: "raw-refresh-value-7364".into(),
            expires_at: 1_700_000_123,
            provider: "nous".into(),
            user_id: "user-42".into(),
            ..Default::default()
        };
        for rendered in [format!("{tokens:?}"), format!("{tokens:#?}")] {
            assert!(!rendered.contains("raw-access-value-9182"));
            assert!(!rendered.contains("raw-refresh-value-7364"));
            assert!(rendered.contains("<redacted>"));
            assert!(rendered.contains("1700000123"));
            assert!(rendered.contains("nous"));
            assert!(rendered.contains("user-42"));
        }

        let record = StoredRecord {
            oauth: Some(tokens),
            session_token: Some("raw-session-value-5544".into()),
            headers: vec![(
                "Authorization".into(),
                "Bearer raw-bearer-value-3322".into(),
            )],
        };
        for rendered in [format!("{record:?}"), format!("{record:#?}")] {
            for secret in [
                "raw-access-value-9182",
                "raw-refresh-value-7364",
                "raw-session-value-5544",
                "raw-bearer-value-3322",
            ] {
                assert!(!rendered.contains(secret), "leaked {secret}: {rendered}");
            }
            assert!(rendered.contains("<redacted>"));
            assert!(rendered.contains("Authorization"));
            assert!(rendered.contains("1700000123"));
            assert!(rendered.contains("user-42"));
        }

        let empty = format!("{:?}", StoredRecord::default());
        assert!(empty.contains("oauth: None"));
        assert!(empty.contains("session_token: None"));

        let env = StoredEnvelope {
            encoding: "plain".into(),
            value: r#"{"sessionToken":"raw-envelope-secret-8877"}"#.into(),
        };
        for rendered in [format!("{env:?}"), format!("{env:#?}")] {
            assert!(!rendered.contains("raw-envelope-secret-8877"));
            assert!(rendered.contains("plain"));
            assert!(rendered.contains("<redacted>"));
        }
    }

    #[test]
    fn token_needs_refresh_respects_skew_and_unknown_expiry() {
        let now = 1_700_000_000;
        assert!(!token_needs_refresh(now + 61, now));
        assert!(token_needs_refresh(now + 60, now));
        assert!(token_needs_refresh(now + 30, now));
        assert!(token_needs_refresh(now - 10, now));
        assert!(token_needs_refresh(0, now));
        assert!(token_needs_refresh(-1, now));
        assert!(token_needs_refresh(i64::MIN, now));
    }

    #[test]
    fn from_gateway_response_rejects_blank_tokens_and_uses_expires_in_fallback() {
        for bad in ["", "   ", "tok with space", "tok\r\n"] {
            assert!(
                NativeTokenSet::from_gateway_response(&serde_json::json!({
                    "access_token": bad
                }))
                .is_err()
            );
        }
        let before = now_unix_secs();
        let parsed = NativeTokenSet::from_gateway_response(&serde_json::json!({
            "access_token": "acc-ok",
            "refresh_token": "   ",
            "expires_at": 0,
            "expires_in": 3600
        }))
        .unwrap();
        assert_eq!(parsed.access_token, "acc-ok");
        assert!(parsed.refresh_token.is_empty());
        assert!(parsed.expires_at >= before + 3600);
    }

    #[test]
    fn windows_config_dir_prefers_valid_appdata_and_falls_back() {
        let root = if cfg!(windows) { r"C:\app" } else { "/tmp/app" };
        let fb = if cfg!(windows) { r"C:\fb" } else { "/tmp/fb" };
        let bad_trav = if cfg!(windows) {
            r"C:\a\..\b"
        } else {
            "/tmp/a/../b"
        };
        let mut called = false;
        let got = windows_config_dir_with(Some(OsStr::new(root)), || {
            called = true;
            Some(PathBuf::from(fb))
        });
        assert!(!called);
        assert_eq!(got, Some(PathBuf::from(root).join(CONFIG_FOLDER)));

        for bad in [None, Some(""), Some("rel/dir"), Some(bad_trav)] {
            assert_eq!(
                windows_config_dir_with(bad.map(OsStr::new), || Some(PathBuf::from(fb))),
                Some(PathBuf::from(fb).join(CONFIG_FOLDER)),
                "appdata={bad:?}"
            );
        }
        assert_eq!(windows_config_dir_with(None, || None), None);
        assert_eq!(
            windows_config_dir_with(Some(OsStr::new("")), || Some(PathBuf::from("rel"))),
            None
        );
        assert_eq!(
            windows_config_dir_with(None, || Some(PathBuf::from(bad_trav))),
            None
        );
        for trav in [r"\\?\C:\a\..\b", r"\\?\C:\a/../b", r"\\?\C:\a/..\b"] {
            assert!(has_parent_dir_component(Path::new(trav), true), "{trav:?}");
        }
        assert!(!has_parent_dir_component(Path::new(r"\\?\C:\a\x..y"), true));
        #[cfg(windows)]
        {
            assert_eq!(
                windows_config_dir_with(Some(OsStr::new(r"\\?\C:\a/../b")), || Some(
                    PathBuf::from(fb)
                )),
                Some(PathBuf::from(fb).join(CONFIG_FOLDER))
            );
            assert_eq!(
                windows_config_dir_with(Some(OsStr::new(r"C:rel")), || Some(PathBuf::from(fb))),
                Some(PathBuf::from(fb).join(CONFIG_FOLDER))
            );
        }
    }
}
