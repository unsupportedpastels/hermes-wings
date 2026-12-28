//! `window.hermesDesktop.cloud.*`: Hermes Cloud sign-in, machine list and
//! per-machine sign-in over [`CloudSession`]. Tokens stay in the keychain; the
//! page gets machine names, URLs and yes/no answers only.

use super::{OptP, Up, arg_str, os_denied, store_dir};
use crate::runtime::open_credential_store;
use crate::upstream::bridge_ops::themes::{atomic_write_0600, open_regular_readonly};
use crate::upstream::connection_store::{delete_token_in, ensure_store_policy, has_token_files};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use wings_i18n::host_bridge as copy;
use wings_protocol::credentials::{NativeTokenSet, RefreshError, set_cloud_renewer};
use wings_protocol::http_proxy::HttpProxyClient;
use wings_protocol::signin::cloud::{CloudError, CloudSession, CloudVault};
use wings_protocol::signin::{normalize_gateway_url, open_system_browser};

pub(crate) const CLOUD_BINDINGS_FILE: &str = "hermes-cloud-agents.json";
const MAX_BINDINGS_BYTES: u64 = 256 * 1024;

pub(crate) type Opener = Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>;
/// One desktop session per config folder, shared by every window.
#[derive(Clone)]
struct Entry {
    session: Arc<CloudSession>,
    open: Opener,
}
type Sessions = Mutex<HashMap<Option<PathBuf>, Entry>>;

struct KeychainVault(Option<PathBuf>);
impl KeychainVault {
    fn dir(&self) -> Option<PathBuf> {
        let dir = self.0.clone().or_else(wings_platform::app_log::config_dir);
        dir.filter(|_| !os_denied())
    }
}
impl CloudVault for KeychainVault {
    fn load(&self, url: &str) -> Option<NativeTokenSet> {
        crate::connect_card::flush_pending_persists();
        let dir = self.dir().filter(|d| has_token_files(d, true))?;
        let store = open_credential_store(Some(dir));
        store.policy().on.then(|| store.load_oauth(url)).flatten()
    }
    fn store(&self, url: &str, tokens: NativeTokenSet) -> Result<(), String> {
        crate::connect_card::flush_pending_persists();
        let dir = self.dir().ok_or(copy::ISOLATED)?;
        let mut store = open_credential_store(Some(ensure_store_policy(&dir)?));
        if !store.policy().on {
            store.set_keychain_encryption(true)?;
        }
        store.save_oauth(url, tokens)
    }
    fn clear(&self, url: &str) {
        delete_token_in(self.0.as_deref(), url, true);
    }
    fn load_registry(&self) -> Option<String> {
        let (file, len) = open_regular_readonly(&self.dir()?.join(CLOUD_BINDINGS_FILE)).ok()?;
        let mut text = String::new();
        let read = file.take(MAX_BINDINGS_BYTES).read_to_string(&mut text);
        (len <= MAX_BINDINGS_BYTES && read.is_ok()).then_some(text)
    }
    fn store_registry(&self, text: &str) {
        if let Some(dir) = self.dir() {
            let _ = atomic_write_0600(&dir.join(CLOUD_BINDINGS_FILE), text.as_bytes());
        }
    }
}

fn sessions() -> &'static Sessions {
    static SESSIONS: OnceLock<Sessions> = OnceLock::new();
    SESSIONS.get_or_init(Sessions::default)
}
fn entry(dir: OptP<'_>) -> Entry {
    let key = dir.map(|d| d.components().as_path().to_path_buf());
    let mut map = sessions().lock().unwrap_or_else(|e| e.into_inner());
    let fresh = || Entry {
        session: Arc::new(CloudSession::new(Box::new(KeychainVault(key.clone())))),
        open: Arc::new(|url| open_system_browser(url, copy::CLOUD_SIGN_IN_FAILED)),
    };
    map.entry(key.clone()).or_insert_with(fresh).clone()
}

/// Returns the shared [`CloudSession`] and browser opener for `dir` (reused by first-run
/// `LightWelcome` so cloud tokens and bindings stay unified with `window.hermesDesktop.cloud`).
pub(crate) fn session_for_dir(dir: OptP<'_>) -> (Arc<CloudSession>, Opener) {
    let e = entry(dir);
    (e.session, e.open)
}

/// Formats a [`CloudError`] with the same localized copy used by the host bridge.
pub(crate) fn error_text(e: CloudError) -> String {
    text(e)
}

/// Lets an expired Cloud machine bearer be minted again without a new sign-in.
pub(super) fn register_renewer() {
    set_cloud_renewer(Arc::new(|base| {
        let dir = crate::upstream::connection_store::default_dir();
        let out = entry(dir.as_deref()).session.renew(base)?;
        Some(out.map_err(|e| match e {
            CloudError::Unavailable | CloudError::RateLimited(_) | CloudError::Storage => {
                RefreshError::Transport(text(e))
            }
            _ => RefreshError::AuthRejected,
        }))
    }));
}

fn text(e: CloudError) -> String {
    match e {
        CloudError::NotSignedIn => copy::CLOUD_NOT_SIGNED_IN,
        CloudError::SessionExpired => copy::CLOUD_SESSION_EXPIRED,
        CloudError::SignedOutWhileConnecting => copy::CLOUD_SIGNED_OUT_WHILE_CONNECTING,
        CloudError::AccessLost => copy::CLOUD_ACCESS_LOST,
        CloudError::AgentNotFound => copy::CLOUD_AGENT_NOT_FOUND,
        CloudError::InsecureUrl => copy::CLOUD_INSECURE_URL,
        CloudError::Unavailable => copy::CLOUD_UNAVAILABLE,
        CloudError::SignInFailed => copy::CLOUD_SIGN_IN_FAILED,
        CloudError::Storage => copy::CLOUD_STORAGE_FAILED,
        CloudError::RateLimited(secs) => return copy::cloud_rate_limited(secs),
    }
    .to_owned()
}
fn refused(e: CloudError) -> Value {
    json!({ "bridgeError": text(e) })
}

pub(super) fn handle(up: &Up, method: &str, args: &[Value]) -> Option<Value> {
    let entry = entry(store_dir(up).as_deref());
    let cloud = &entry.session;
    Some(match method {
        "cloud.status" => {
            json!({ "portalBaseUrl": cloud.portal_base_url(), "signedIn": cloud.signed_in() })
        }
        "cloud.login" => match cloud.login(|url| (entry.open)(url)) {
            Err(e) => refused(e),
            Ok(o) if o.cancelled => {
                json!({ "ok": false, "signedIn": o.signed_in, "cancelled": true })
            }
            Ok(o) => json!({ "ok": o.signed_in, "signedIn": o.signed_in }),
        },
        "cloud.cancelLogin" => {
            // The same button also ends a pending sign-in to a single gateway.
            json!({ "cancelled": cloud.cancel_login() | up.cancel_active_oauth_login() })
        }
        "cloud.loginUrl" => json!({ "url": cloud.pending_login_url() }),
        "cloud.logout" => {
            let cleared = cloud.logout();
            forget_sign_ins(up, &cleared);
            cleared
                .iter()
                .for_each(|u| crate::unsent_glue::signed_out(u));
            json!({ "ok": true, "signedIn": cloud.signed_in() })
        }
        "cloud.discover" => cloud.discover().unwrap_or_else(refused),
        "cloud.agentSignIn" => {
            let url = arg_str(args, 0).unwrap_or("");
            match cloud.agent_sign_in(url, arg_str(args, 1)) {
                Ok(base) => json!({ "baseUrl": base, "connected": true }),
                Err(e) => refused(e),
            }
        }
        _ => return None,
    })
}
/// A saved Cloud machine whose bearer was cleared no longer reads as signed in.
fn forget_sign_ins(up: &Up, cleared: &[String]) {
    up.with_store(|s| {
        let mut list = s.list().to_vec();
        let mut changed = false;
        for row in list.iter_mut().filter(|r| r.kind == "cloud") {
            let gone = normalize_gateway_url(&row.url).is_some_and(|u| cleared.contains(&u));
            changed |= gone && row.oauth_connected;
            row.oauth_connected &= !gone;
        }
        if changed {
            let _ = s.save_all(list);
        }
    });
}

/// The client for a request scoped to a saved Cloud machine other than the
/// connected gateway (Transfer to Cloud talks to both). `None`: use the
/// connected gateway.
pub(crate) fn client_for(up: &Up, connection_id: Option<&str>) -> Option<HttpProxyClient> {
    let row = up.with_store(|s| s.get(connection_id?))?;
    let scope = [json!({ "connectionId": row.id })];
    (row.kind == "cloud").then(|| super::vs::scoped_client(up, &scope))?
}

#[cfg(test)]
#[path = "bridge_ops_cloud_tests.rs"]
pub(super) mod tests;
