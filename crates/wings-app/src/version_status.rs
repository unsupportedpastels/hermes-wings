//! Pure derivation of client and backend version-pill update hints and states,
//! mirroring Hermes Desktop `6ecdb1f5` `apps/desktop/src/lib/version-status.ts:136-215`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Map, Value, json};
use wings_i18n::generated::strings;
use wings_protocol::api::Connection;
use wings_protocol::credentials::normalize_base_url;
use wings_protocol::http_proxy::{HttpProxyClient, ProxyRequest};
use wings_shell::model::StatusBarModel;

use crate::APP_VERSION;
use crate::runtime::gateway_bridge_mode;
use crate::upstream::GatewayPortalUpstream;
use crate::upstream::connection_store::{
    LOCAL_CONNECTION_ID, SavedConnection, find_config, load_token_in,
};

type Rx = async_channel::Receiver<Value>;

/// Bounded per-call timeout for `getVersion` (`electron/main.ts:16213`, `timeoutMs: 5000`).
const VERSION_FETCH_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_VERSION_CALLS: usize = 8;
static ACTIVE_VERSION_CALLS: AtomicUsize = AtomicUsize::new(0);

struct VersionSlot;

impl VersionSlot {
    fn try_acquire() -> Option<Self> {
        let bump = |n| (n < MAX_VERSION_CALLS).then_some(n + 1);
        ACTIVE_VERSION_CALLS
            .try_update(Ordering::AcqRel, Ordering::Acquire, bump)
            .ok()
            .map(|_| Self)
    }
}

impl Drop for VersionSlot {
    fn drop(&mut self) {
        ACTIVE_VERSION_CALLS.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Update target represented by a status-bar version pill.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UpdateTarget {
    Client,
    Backend,
}

/// Inputs to [`resolve_version_status`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VersionStatusInput<'a> {
    pub(crate) target: UpdateTarget,
    pub(crate) version: Option<&'a str>,
    pub(crate) sha: Option<&'a str>,
    pub(crate) stable: bool,
    pub(crate) behind: u64,
    pub(crate) update_available: bool,
    pub(crate) applying: bool,
    pub(crate) restarting: bool,
    pub(crate) waiting_hint: Option<&'a str>,
}

/// Derived update state, optional suffix hint, and `unknown` flag for one target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VersionStatus {
    pub(crate) has_update: bool,
    pub(crate) hint: Option<String>,
    pub(crate) unknown: bool,
}

fn resolve_client_app_version(stamped: Option<&'static str>) -> &'static str {
    stamped
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(APP_VERSION)
}

/// Returns the stamped `WINGS_APP_VERSION` when non-empty at build time,
/// overriding [`APP_VERSION`] (`0.1.0` from `Cargo.toml`).
pub(crate) fn client_app_version() -> &'static str {
    resolve_client_app_version(option_env!("WINGS_APP_VERSION"))
}

fn ready_rx(val: Value) -> Rx {
    let (tx, rx) = async_channel::bounded(1);
    let _ = tx.try_send(val);
    rx
}

struct VersionScope<'a> {
    connection_id: Option<&'a str>,
    profile: Option<&'a str>,
}

struct VersionTarget {
    client: HttpProxyClient,
    profile: Option<String>,
}

fn scope_field<'a>(obj: &'a Map<String, Value>, key: &str) -> Result<Option<&'a str>, ()> {
    let Some(raw) = obj.get(key).and_then(Value::as_str) else {
        return Ok(None);
    };
    if raw.chars().any(char::is_control) {
        return Err(());
    }
    let trimmed = raw.trim();
    Ok((!trimmed.is_empty()).then_some(trimmed))
}

fn parse_version_scope(args: &[Value]) -> Result<VersionScope<'_>, ()> {
    let Some(obj) = args.first().and_then(Value::as_object) else {
        return Ok(VersionScope {
            connection_id: None,
            profile: None,
        });
    };
    Ok(VersionScope {
        connection_id: scope_field(obj, "connectionId")?,
        profile: scope_field(obj, "profile")?,
    })
}

/// Under test guards only a plain `http:` test server may be asked.
pub(crate) fn can_fetch_url(url: &str, denied: bool) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return false;
    }
    let plain_http = trimmed
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("http://"));
    !denied || plain_http
}

fn client_for_entry(
    entry: &SavedConnection,
    active: Option<HttpProxyClient>,
    store_dir: Option<&Path>,
    scope_profile: Option<&str>,
) -> Option<VersionTarget> {
    if !matches!(entry.kind.as_str(), "remote" | "cloud") {
        return None;
    }
    let norm = normalize_base_url(&entry.url);
    if norm.is_empty() {
        return None;
    }
    let oauth = entry.auth_mode == "oauth";
    let profile = scope_profile.map(str::to_owned);
    if let Some(cur) = active
        && normalize_base_url(&cur.connection().url) == norm
        && cur.connection().oauth == oauth
    {
        return Some(VersionTarget {
            client: cur,
            profile,
        });
    }
    let token = load_token_in(store_dir, &entry.url, oauth).unwrap_or_default();
    let conn = Connection {
        url: entry.url.clone(),
        token,
        oauth,
        profile: scope_profile.unwrap_or(entry.profile.trim()).to_owned(),
    };
    HttpProxyClient::new(conn)
        .ok()
        .map(|client| VersionTarget { client, profile })
}

/// Resolves the `getVersion(scope)` gateway target (`electron/main.ts:16212,16257`).
/// Explicit `connectionId` stays registry-scoped (never falling back to an
/// unrelated active gateway); `"local"` matches only a loopback active gateway.
fn resolve_version_target(up: &GatewayPortalUpstream, args: &[Value]) -> Option<VersionTarget> {
    let scope = parse_version_scope(args).ok()?;
    let active = up.http_client();
    if let Some(id) = scope.connection_id {
        if id == LOCAL_CONNECTION_ID {
            let client =
                active.filter(|c| gateway_bridge_mode(Some(&c.connection().url)) == "local")?;
            return Some(VersionTarget {
                client,
                profile: scope.profile.map(str::to_owned),
            });
        }
        let (dir, entry) = up.with_store(|s| (s.dir().map(PathBuf::from), s.get(id)));
        return client_for_entry(&entry?, active, dir.as_deref(), scope.profile);
    }
    if let Some(profile) = scope.profile {
        let (dir, entry) =
            up.with_store(|s| (s.dir().map(PathBuf::from), find_config(s.list(), profile)));
        if let Some(entry) = entry {
            return client_for_entry(&entry, active, dir.as_deref(), Some(profile));
        }
        return Some(VersionTarget {
            client: active?,
            profile: Some(profile.to_owned()),
        });
    }
    Some(VersionTarget {
        client: active?,
        profile: None,
    })
}

/// The client for one saved machine, never the active gateway by mistake.
pub(crate) fn scoped_client(
    up: &GatewayPortalUpstream,
    scope: &[Value],
) -> Option<HttpProxyClient> {
    resolve_version_target(up, scope).map(|t| t.client)
}

async fn fetch_server_version_async(
    client: &HttpProxyClient,
    profile: Option<&str>,
) -> Option<String> {
    for path in ["/api/status", "/api/health"] {
        let req = ProxyRequest {
            method: "GET".into(),
            path: path.into(),
            profile: profile.map(str::to_owned),
            ..Default::default()
        };
        let Ok(resp) = client.forward_async(&req).await else {
            continue;
        };
        if !(200..=299).contains(&resp.status) {
            continue;
        }
        if let Ok(body) = serde_json::from_slice::<Value>(&resp.body)
            && let Some(ver) = crate::live_rest::parse_server_version(&body)
        {
            return Some(ver);
        }
    }
    None
}

/// Resolves the target gateway's version via `GET /api/status` (falling back to
/// `GET /api/health`) on the shared Tokio runtime with a bounded `timeout`,
/// returning `""` when disconnected, unreachable, timed out, or blocked by
/// isolation guards for non-HTTP URLs.
fn live_backend_version_with_timeout(
    http: Option<&HttpProxyClient>,
    profile: Option<&str>,
    denied: bool,
    timeout: Duration,
) -> String {
    let Some(client) = http.filter(|c| can_fetch_url(&c.connection().url, denied)) else {
        return String::new();
    };
    let Some(rt) = crate::live_rest::shared_runtime() else {
        return String::new();
    };
    let (client, profile) = (client.clone(), profile.map(str::to_owned));
    let (tx, rx) = async_channel::bounded(1);
    rt.spawn(async move {
        let ver = tokio::time::timeout(
            timeout,
            fetch_server_version_async(&client, profile.as_deref()),
        )
        .await
        .ok()
        .flatten();
        let _ = tx.try_send(ver);
    });
    rx.recv_blocking().ok().flatten().unwrap_or_default()
}

fn build_version_payload(backend_version: String, denied: bool) -> Value {
    let platform = match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        os => os,
    };
    let hermes_root = (!denied)
        .then(wings_platform::hermes_home::resolve_desktop_hermes_home)
        .flatten()
        .map(|dir| dir.to_string_lossy().into_owned())
        .unwrap_or_default();
    json!({
        "appVersion": client_app_version(),
        "backendVersion": backend_version,
        "electronVersion": "0.0.0",
        "nodeVersion": "0.0.0",
        "platform": platform,
        "hermesRoot": hermes_root,
    })
}

/// Builds the `window.hermesDesktop.getVersion(scope?)` payload for `up`.
///
/// Uses [`client_app_version`] (`WINGS_APP_VERSION` overrides `Cargo.toml`'s
/// `0.1.0`), queries the resolved `scope` target (or active gateway when
/// unscoped) with [`VERSION_FETCH_TIMEOUT`], and reads `hermesRoot` only when
/// `denied` is `false` (never creating the Hermes home directory).
pub(crate) fn build_scoped_get_version(
    up: &GatewayPortalUpstream,
    args: &[Value],
    denied: bool,
) -> Value {
    let target = resolve_version_target(up, args);
    let backend = live_backend_version_with_timeout(
        target.as_ref().map(|t| &t.client),
        target.as_ref().and_then(|t| t.profile.as_deref()),
        denied,
        VERSION_FETCH_TIMEOUT,
    );
    build_version_payload(backend, denied)
}

/// Spawns `getVersion(scope?)` on a bounded OS worker thread whenever `up` has
/// an active connection or `args` supplies a non-empty `scope`, so store reads,
/// credential loads, and bounded HTTP probes never occupy GPUI's UI thread or
/// `background_executor`. Returns `None` when offline and unscoped because no
/// store or network I/O is needed.
pub(crate) fn spawn_get_version(
    up: &Arc<GatewayPortalUpstream>,
    args: &[Value],
    denied: bool,
) -> Option<Rx> {
    let Ok(scope) = parse_version_scope(args) else {
        return Some(ready_rx(build_version_payload(String::new(), denied)));
    };
    let scoped = scope.connection_id.is_some() || scope.profile.is_some();
    let active = up.http_client();
    if active.is_none() && !scoped {
        return None;
    }
    if !scoped
        && let Some(ref client) = active
        && !can_fetch_url(&client.connection().url, denied)
    {
        return Some(ready_rx(build_version_payload(String::new(), denied)));
    }
    let Some(slot) = VersionSlot::try_acquire() else {
        return Some(ready_rx(build_version_payload(String::new(), denied)));
    };
    let (tx, rx) = async_channel::bounded(1);
    let (tx_err, up, args) = (tx.clone(), Arc::clone(up), args.to_vec());
    let spawned = std::thread::Builder::new()
        .name("wings-version".into())
        .spawn(move || {
            let val = build_scoped_get_version(&up, &args, denied);
            drop(slot);
            let _ = tx.send_blocking(val);
        });
    if spawned.is_err() {
        let _ = tx_err.try_send(build_version_payload(String::new(), denied));
    }
    Some(rx)
}

fn trimmed(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

fn short_version(raw: &str) -> &str {
    let s = raw.trim();
    let v = s.strip_prefix('v').unwrap_or(s);
    let base = if v.len() > 6 && v.as_bytes()[v.len() - 6..].eq_ignore_ascii_case(b".dirty") {
        &v[..v.len() - 6]
    } else {
        v
    };
    if let Some(dot) = base.rfind('.')
        && let Some(suffix) = base.get(dot + 1..)
        && suffix.len() >= 2
        && suffix.as_bytes()[0].eq_ignore_ascii_case(&b'g')
        && suffix.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
        && let Some(plus) = base[..dot].rfind('+')
        && let Some(dist) = base.get(plus + 1..dot)
        && !dist.is_empty()
        && dist.bytes().all(|b| b.is_ascii_digit())
    {
        return &base[..dot];
    }
    v
}

fn clean_version(raw: Option<&str>) -> Option<&str> {
    trimmed(raw)
        .filter(|s| !s.eq_ignore_ascii_case(strings::SHELL_STATUSBAR_UNKNOWN))
        .map(short_version)
        .filter(|s| !s.is_empty())
}

/// Resolves the update flag, suffix hint (`(+N)`, `(update)`, or `· restart`),
/// and `unknown` flag for a client or backend version pill (`version-status.ts:136-216`).
pub(crate) fn resolve_version_status(input: &VersionStatusInput<'_>) -> VersionStatus {
    let version = clean_version(input.version);
    let sha = trimmed(input.sha);
    let client = input.target == UpdateTarget::Client;
    let busy = input.applying || input.restarting;
    let available = input.behind > 0 || input.update_available;
    let hint = if busy {
        let tag = if input.restarting {
            strings::SHELL_STATUSBAR_RESTART
        } else {
            trimmed(input.waiting_hint).unwrap_or(strings::SHELL_STATUSBAR_UPDATE)
        };
        Some(format!("· {tag}"))
    } else if !input.stable && input.behind > 0 {
        Some(format!("(+{})", input.behind))
    } else if available {
        Some(format!("({})", strings::SHELL_STATUSBAR_UPDATE))
    } else {
        None
    };
    let unknown = version.is_none() && !(client && sha.is_some()) && !busy && !available;
    VersionStatus {
        has_update: !busy && available,
        hint,
        unknown,
    }
}

/// How many changes behind the gateway in front is, or `None` when it is up to date, has not said
/// so, or belongs to Hermes Cloud, which updates its agents itself.
pub(crate) fn behind(client: &wings_protocol::core::Client) -> Option<i64> {
    let url = client.gateway_url()?;
    let cloud = wings_protocol::fleet_roster::is_hermes_cloud_url(url);
    let tab = client.tabs.get(client.selected).filter(|_| !cloud)?;
    tab.chat.host.behind.filter(|n| *n != 0)
}

/// Reconciles split client/backend update flags and hints on `bar`.
/// Preserves explicit non-empty custom hints (such as `"(+3)"`) while filling
/// the default `"(update)"` suffix whenever an update flag is set.
///
/// The gateway names no `sha`, `stable`, `applying` or `restarting`, so those stay unset.
pub(crate) fn sync_version_updates(bar: &mut StatusBarModel, connected: bool) {
    let client = resolve_version_status(&VersionStatusInput {
        target: UpdateTarget::Client,
        version: bar.client_version.as_deref(),
        sha: None,
        stable: false,
        behind: 0,
        update_available: bar.client_update_available,
        applying: false,
        restarting: false,
        waiting_hint: None,
    });
    bar.client_update_available = client.has_update;
    bar.client_update_hint = if client.unknown {
        None
    } else {
        trimmed(bar.client_update_hint.as_deref())
            .map(str::to_owned)
            .or(client.hint)
    };

    if !connected {
        bar.backend_update_available = false;
        bar.backend_update_hint = None;
        return;
    }
    let backend = resolve_version_status(&VersionStatusInput {
        target: UpdateTarget::Backend,
        version: bar.backend_version.as_deref(),
        sha: None,
        stable: false,
        behind: 0,
        update_available: bar.backend_update_available,
        applying: false,
        restarting: false,
        waiting_hint: None,
    });
    bar.backend_update_available = backend.has_update;
    bar.backend_update_hint = if backend.unknown {
        None
    } else {
        trimmed(bar.backend_update_hint.as_deref())
            .map(str::to_owned)
            .or(backend.hint)
    };
}

#[cfg(test)]
#[path = "version_status_extra_tests.rs"]
mod extra_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn base_input(target: UpdateTarget) -> VersionStatusInput<'static> {
        VersionStatusInput {
            target,
            version: None,
            sha: None,
            stable: false,
            behind: 0,
            update_available: false,
            applying: false,
            restarting: false,
            waiting_hint: None,
        }
    }

    #[test]
    fn resolve_version_status_covers_main_stable_busy_and_unknown() {
        assert!(!client_app_version().is_empty());

        let up_to_date = resolve_version_status(&VersionStatusInput {
            version: Some("v1.0.6+242.gabc1234.dirty"),
            ..base_input(UpdateTarget::Client)
        });
        assert!(!up_to_date.has_update && !up_to_date.unknown && up_to_date.hint.is_none());

        let uncountable = resolve_version_status(&VersionStatusInput {
            version: Some("1.0.6"),
            update_available: true,
            ..base_input(UpdateTarget::Client)
        });
        assert!(uncountable.has_update && !uncountable.unknown);
        assert_eq!(uncountable.hint.as_deref(), Some("(update)"));

        let main_behind = resolve_version_status(&VersionStatusInput {
            version: Some("1.0.4"),
            behind: 12,
            ..base_input(UpdateTarget::Backend)
        });
        assert!(main_behind.has_update);
        assert_eq!(main_behind.hint.as_deref(), Some("(+12)"));

        let stable_behind = resolve_version_status(&VersionStatusInput {
            version: Some("1.0.4"),
            stable: true,
            behind: 12,
            ..base_input(UpdateTarget::Backend)
        });
        assert!(stable_behind.has_update);
        assert_eq!(stable_behind.hint.as_deref(), Some("(update)"));

        let restarting = resolve_version_status(&VersionStatusInput {
            version: Some("1.0.4"),
            behind: 4,
            applying: true,
            restarting: true,
            ..base_input(UpdateTarget::Backend)
        });
        assert!(!restarting.has_update);
        assert_eq!(restarting.hint.as_deref(), Some("· restart"));

        let waiting = resolve_version_status(&VersionStatusInput {
            version: Some("1.0.4"),
            applying: true,
            waiting_hint: Some("1 running"),
            ..base_input(UpdateTarget::Backend)
        });
        assert!(!waiting.has_update);
        assert_eq!(waiting.hint.as_deref(), Some("· 1 running"));

        let unknown = resolve_version_status(&VersionStatusInput {
            version: Some("unknown"),
            ..base_input(UpdateTarget::Backend)
        });
        assert!(unknown.unknown && !unknown.has_update && unknown.hint.is_none());

        let sha_client = resolve_version_status(&VersionStatusInput {
            sha: Some("abcdef1"),
            ..base_input(UpdateTarget::Client)
        });
        assert!(!sha_client.unknown && sha_client.hint.is_none());
    }

    #[test]
    fn sync_version_updates_splits_client_and_backend_and_clears_offline_backend() {
        let mut bar = StatusBarModel {
            client_version: Some("0.1.0".into()),
            backend_version: Some("1.0.4".into()),
            client_update_available: true,
            backend_update_available: true,
            backend_update_hint: Some("(+7)".into()),
            ..StatusBarModel::default()
        };
        sync_version_updates(&mut bar, true);
        assert!(bar.client_update_available && bar.backend_update_available);
        assert_eq!(bar.client_update_hint.as_deref(), Some("(update)"));
        assert_eq!(bar.backend_update_hint.as_deref(), Some("(+7)"));

        sync_version_updates(&mut bar, false);
        assert!(bar.client_update_available);
        assert_eq!(bar.client_update_hint.as_deref(), Some("(update)"));
        assert!(!bar.backend_update_available);
        assert_eq!(bar.backend_update_hint, None);

        let mut unknown_backend = StatusBarModel {
            client_version: Some("0.1.0".into()),
            backend_version: Some("unknown".into()),
            backend_update_hint: Some("stale".into()),
            ..StatusBarModel::default()
        };
        sync_version_updates(&mut unknown_backend, true);
        assert_eq!(unknown_backend.backend_update_hint, None);
    }
}
