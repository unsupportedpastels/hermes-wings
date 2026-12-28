//! Host controller for the optional `hermes-worker` background sidecar.
//!
//! Mirrors Hermes Desktop's worker sidecar: `status`, `enable`, and `disable` per
//! gateway connection, with one connection owning the installed service at a time.
//! Enrollment tokens are fetched by the host and handed to `install-service` over
//! stdin only; they never reach the webview, argv, the environment, or disk.

#[path = "worker_sidecar_binary.rs"]
mod binary;
#[path = "worker_sidecar_store.rs"]
mod store;
#[cfg(test)]
#[path = "worker_sidecar_tests.rs"]
mod tests;

pub use binary::{
    CommandOutput, DownloadSpec, find_worker_binary, install_worker_binary, run_worker_command,
};
pub use store::{Entry, Store, WORKER_SIDECAR_SETTINGS_FILE, is_valid_worker_id};

use store::normalized_gateway_url;

use serde::Serialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use url::{Host, Url};

const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
const INSTALL_TIMEOUT: Duration = Duration::from_secs(600);
const ENROLL_PATH: &str = "/api/plugins/remote-workers/enroll";

/// Operations run one at a time: the service and its metadata are shared by all connections.
static SERIAL: Mutex<()> = Mutex::new(());

/// How a gateway connection is reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RemoteKind {
    Cloud,
    Local,
    Ssh,
    Url,
}

impl RemoteKind {
    /// Parses a connection kind; saved `remote` connections are `url`.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "cloud" => Some(Self::Cloud),
            "local" => Some(Self::Local),
            "ssh" => Some(Self::Ssh),
            "remote" | "url" => Some(Self::Url),
            _ => None,
        }
    }
}

/// Connection registry, gateway, and process access supplied by the app.
pub trait SidecarHost {
    /// Kind of a registered connection.
    fn connection_kind(&self, id: &str) -> Option<RemoteKind>;
    /// Gateway URL of a registered connection.
    fn connection_url(&self, id: &str) -> Option<String>;
    /// `true` only when the registry was read and no longer lists `id`.
    fn connection_removed(&self, id: &str) -> bool;
    /// `POST`s to the connection's gateway from the host process.
    fn post_gateway(&self, id: &str, path: &str, body: Option<Value>) -> Result<Value, String>;
    /// `POST`s to `id`'s gateway only when its normalized URL still matches `expected_gateway_url`.
    fn post_gateway_checked(
        &self,
        id: &str,
        expected_gateway_url: &str,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, String> {
        let current = self
            .connection_url(id)
            .as_deref()
            .and_then(normalized_gateway_url);
        let Some(expected) = normalized_gateway_url(expected_gateway_url) else {
            return Err(gateway_mismatch_error(
                id,
                expected_gateway_url,
                current.as_deref().unwrap_or(""),
            ));
        };
        match current.as_deref() {
            Some(cur) if cur != expected => Err(gateway_mismatch_error(id, &expected, cur)),
            None => Err("Connection not found.".into()),
            Some(_) => self.post_gateway(id, path, body),
        }
    }
    /// Runs `hermes-worker`.
    fn run(
        &self,
        binary: &Path,
        args: &[String],
        stdin: Option<&str>,
        timeout: Duration,
    ) -> Result<CommandOutput, String> {
        run_worker_command(binary, args, stdin, timeout)
    }
    /// Pinned release to install when no binary is present.
    fn download_spec(&self) -> Option<DownloadSpec> {
        None
    }
    /// Downloads a pinned release.
    fn fetch(&self, _url: &str) -> Result<Vec<u8>, String> {
        Err("hermes-worker downloads are not available.".into())
    }
    /// Records a line in the app log.
    fn log(&self, _line: &str) {}
}

/// `workerSidecar.status` result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub connection_id: String,
    pub enabled: bool,
    pub worker_id: Option<String>,
    pub hub_key: Option<String>,
    pub ws_url: Option<String>,
    pub binary_installed: bool,
    pub remote_kind: Option<RemoteKind>,
    pub can_download: bool,
    pub owner: bool,
    pub evicted: bool,
    pub pending: bool,
    pub owner_connection_id: Option<String>,
    pub owned_by_other: bool,
}

/// `workerSidecar.enable` options.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EnableOptions {
    pub label: Option<String>,
    pub remote_kind: Option<RemoteKind>,
    pub force_reclaim: bool,
}

/// `workerSidecar.disable` result; failures are reported, never thrown.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DisableResult {
    pub ok: bool,
    pub partial_failure: bool,
    pub uninstalled: bool,
    pub revoked: bool,
    pub errors: Vec<String>,
    pub status: Status,
}

struct Enrollment {
    token: String,
    hub_key: String,
    ws_url: Option<String>,
    worker_id: Option<String>,
}

fn redact(text: &str, token: &str) -> String {
    text.replace(token, "[redacted]")
}

fn parse_ws_url(raw: &str) -> Option<Url> {
    let url = Url::parse(raw.trim()).ok()?;
    (matches!(url.scheme(), "ws" | "wss") && url.has_host()).then_some(url)
}

/// A WebSocket URL still reachable once an SSH tunnel closes (not loopback or unspecified).
fn is_durable_ws_url(raw: &str) -> bool {
    parse_ws_url(raw).is_some_and(|url| match url.host() {
        Some(Host::Domain(name)) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            !name.is_empty() && name != "localhost" && !name.ends_with(".localhost")
        }
        Some(Host::Ipv4(ip)) => !ip.is_loopback() && !ip.is_unspecified(),
        Some(Host::Ipv6(ip)) => {
            let ip = ip.to_canonical();
            !ip.is_loopback() && !ip.is_unspecified()
        }
        None => false,
    })
}

/// Derives `<gateway>/api/ws` from an HTTP(S) or WS(S) gateway URL.
fn ws_url_from_gateway_url(raw: &str) -> Option<String> {
    let mut url = Url::parse(raw.trim()).ok()?;
    let scheme = match url.scheme() {
        "https" | "wss" => "wss",
        "http" | "ws" => "ws",
        _ => return None,
    };
    url.set_scheme(scheme).ok()?;
    let base = url.path().trim_end_matches('/');
    let path = if base.ends_with("/api/ws") {
        base.to_owned()
    } else {
        format!("{base}/api/ws")
    };
    url.set_path(&path);
    url.set_query(None);
    url.set_fragment(None);
    Some(url.into())
}

fn resolve_ws_url(
    kind: Option<RemoteKind>,
    enrolled: Option<String>,
    gateway: Option<String>,
) -> Result<String, String> {
    if kind == Some(RemoteKind::Ssh) {
        return enrolled.filter(|url| is_durable_ws_url(url)).ok_or_else(|| {
            "SSH connections use a temporary tunnel; background workers require the gateway to return a durable non-loopback ws:// or wss:// URL.".into()
        });
    }
    enrolled
        .or_else(|| ws_url_from_gateway_url(&gateway?))
        .filter(|url| parse_ws_url(url).is_some())
        .ok_or_else(|| "Gateway did not return a valid WebSocket URL for hermes-worker.".to_owned())
}

fn parse_enrollment(raw: &Value) -> Result<Enrollment, String> {
    let field = |keys: &[&str]| raw.as_object().and_then(|rec| store::text(rec, keys));
    let token = field(&["token", "enroll_token", "worker_token"])
        .ok_or("Gateway enrollment response did not include a worker token.")?;
    let hub_key = field(&["hubKey", "hub_key"])
        .ok_or("Gateway enrollment response did not include a hub key.")?;
    let ws_url = field(&["wsUrl", "ws_url", "url"]);
    // Both values are saved to disk and passed in argv, where the token must never appear.
    if hub_key.contains(&token) || ws_url.as_ref().is_some_and(|url| url.contains(&token)) {
        return Err("Gateway enrollment response exposed the worker token.".into());
    }
    Ok(Enrollment {
        token,
        hub_key,
        ws_url,
        worker_id: field(&["workerId", "worker_id"]).filter(|id| is_valid_worker_id(id)),
    })
}

/// Validates `install-service --json` output and returns the installed worker id.
fn parse_receipt(stdout: &str) -> Result<String, String> {
    if stdout.trim().is_empty() {
        return Err(
            "hermes-worker install-service did not return a JSON enrollment receipt.".into(),
        );
    }
    let raw: Value = serde_json::from_str(stdout.trim()).map_err(
        |_| "hermes-worker install-service returned an invalid JSON enrollment receipt.",
    )?;
    let rec = raw
        .as_object()
        .ok_or("hermes-worker install-service receipt must be a JSON object.")?;
    let id = store::text(rec, &["worker_id"])
        .filter(|id| is_valid_worker_id(id))
        .ok_or("hermes-worker install-service receipt did not include a valid worker_id.")?;
    if rec.get("installed") == Some(&Value::Bool(false)) {
        return Err(
            "hermes-worker install-service reported that the service was not installed.".into(),
        );
    }
    Ok(id)
}

/// Last non-blank output line, preferring stderr, as `: <line>`.
fn detail(output: &CommandOutput) -> String {
    let text = if output.stderr.is_empty() {
        &output.stdout
    } else {
        &output.stderr
    };
    let last = text.lines().map(str::trim).rfind(|line| !line.is_empty());
    last.map_or_else(String::new, |line| format!(": {line}"))
}

/// Error returned when a saved connection no longer points to the enrolled gateway.
pub fn gateway_mismatch_error(id: &str, expected: &str, current: &str) -> String {
    let expected = if expected.is_empty() {
        "<empty>"
    } else {
        expected
    };
    let current = if current.is_empty() {
        "<empty>"
    } else {
        current
    };
    format!(
        "connection \"{id}\" now points to {current} instead of enrollment gateway {expected}; request was not sent to {current} and cleanup on {expected} may still be pending"
    )
}

fn is_invocation_failure(output: &CommandOutput, lower: &str) -> bool {
    if output.code < 0 || matches!(output.code, 126..=255) {
        return true;
    }
    [
        "command not found",
        "executable file not found",
        "not recognized as an internal or external command",
        "program not found",
        "enoent",
        "failed to spawn",
        "failed to execute",
        "failed to invoke",
        "could not execute",
        "cannot execute",
        "unable to execute",
        "permission denied",
        "access is denied",
        "access denied",
        "os error 13",
    ]
    .iter()
    .any(|phrase| lower.contains(phrase))
}

fn has_unit_absent(line: &str) -> bool {
    let idx = ["unit file ", "unit "].into_iter().find_map(|needle| {
        line.match_indices(needle)
            .find(|(i, _)| *i == 0 || !line.as_bytes()[*i - 1].is_ascii_alphanumeric())
            .map(|(i, _)| i)
    });
    idx.is_some_and(|pos| {
        let tail = &line[pos..];
        [
            "not loaded",
            "not found",
            "could not be found",
            "does not exist",
        ]
        .iter()
        .any(|phrase| tail.contains(phrase))
    })
}

fn is_service_file_absent(line: &str) -> bool {
    (line.contains(".plist") || line.contains(".service"))
        && (line.contains("no such file or directory")
            || line.contains("cannot find the file")
            || line.contains("does not exist"))
}

fn service_missing(output: &CommandOutput) -> bool {
    let lower = format!("{}\n{}", output.stderr, output.stdout).to_lowercase();
    if is_invocation_failure(output, &lower) {
        return false;
    }
    if output.code == 1060 {
        return true;
    }
    const PHRASES: &[&str] = &[
        "service not installed",
        "service is not installed",
        "worker not installed",
        "worker is not installed",
        "no such service",
        "service not found",
        "could not find service",
        "could not find specified service",
        "could not find requested service",
        "cannot find the specified service",
        "service does not exist",
        "specified service does not exist",
        "does not exist as an installed service",
    ];
    lower.lines().any(|line| {
        PHRASES.iter().any(|phrase| line.contains(phrase))
            || (line.contains("failed 1060") && (line.contains("service") || line.contains("[sc]")))
            || has_unit_absent(line)
            || is_service_file_absent(line)
    })
}

/// Refuses while another connection owns the service. Returns `true` when a removed
/// connection's leftover service should be reclaimed first.
fn check_owner(store: &Store, id: &str, force_reclaim: bool) -> Result<bool, String> {
    let Some((owner, entry)) = store.owner_other_than(id) else {
        return Ok(false);
    };
    if entry.evicted {
        return if force_reclaim {
            Ok(true)
        } else {
            Err(format!(
                "Background worker service is still owned by removed connection \"{owner}\". Disable \"{owner}\" first (or pass forceReclaim) to uninstall and reclaim it."
            ))
        };
    }
    let state = if entry.pending {
        "has a pending or incomplete installation owned"
    } else {
        "is currently owned"
    };
    Err(format!(
        "Background worker service {state} by connection \"{owner}\". Disable it there before enabling it for \"{id}\"."
    ))
}

/// Serialized `status` / `enable` / `disable` over one metadata file.
pub struct WorkerSidecar<H> {
    host: H,
    settings: Option<PathBuf>,
    hermes_home: Option<PathBuf>,
}

impl<H: SidecarHost> WorkerSidecar<H> {
    /// `settings` is the metadata file and `hermes_home` the root holding `tools/hermes-worker`.
    pub fn new(host: H, settings: Option<PathBuf>, hermes_home: Option<PathBuf>) -> Self {
        Self {
            host,
            settings,
            hermes_home,
        }
    }

    /// Current state for `id`.
    pub fn status(&self, id: &str) -> Status {
        let _serial = self.begin();
        self.read_status(id.trim())
    }

    /// Enrolls this computer with the gateway and installs the background service.
    pub fn enable(&self, id: &str, opts: &EnableOptions) -> Result<Status, String> {
        let _serial = self.begin();
        let id = id.trim();
        if id.is_empty() || id == "local" {
            return Err("Background worker requires a remote gateway connection.".into());
        }
        let initial = self.read();
        let reclaim = check_owner(&initial, id, opts.force_reclaim)?;
        let binary = self.ensure_binary()?;
        if reclaim {
            self.reclaim_removed_owner(id)?;
        }
        let kind = self.host.connection_kind(id).or(opts.remote_kind);
        let gateway_url = self
            .host
            .connection_url(id)
            .as_deref()
            .and_then(normalized_gateway_url);
        let known = initial
            .connections
            .get(id)
            .filter(|e| {
                e.gateway_url
                    .as_deref()
                    .is_none_or(|g| Some(g) == gateway_url.as_deref())
            })
            .map(|e| e.worker_id.clone());
        let requested = known.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let mut body = json!({ "worker_id": requested });
        if let Some(label) = opts.label.as_deref().map(str::trim)
            && !label.is_empty()
        {
            body["label"] = label.into();
        }
        let raw = match gateway_url.as_deref() {
            Some(expected) => {
                self.host
                    .post_gateway_checked(id, expected, ENROLL_PATH, Some(body))?
            }
            None => self.host.post_gateway(id, ENROLL_PATH, Some(body))?,
        };
        let Enrollment {
            token,
            hub_key,
            ws_url,
            worker_id,
        } = parse_enrollment(&raw)?;
        let ws_url = resolve_ws_url(kind, ws_url, gateway_url.clone())?;
        let entry = Entry {
            gateway_url,
            hub_key,
            owner: true,
            pending: true,
            worker_id: worker_id.unwrap_or(requested),
            ws_url,
            ..Entry::default()
        };
        // Saved before the install so an interrupted one can still be cleaned up.
        let had_previous = initial.connections.contains_key(id);
        self.save_entry(id, entry.clone())?;

        let mut receipt = None;
        if let Err(error) = self.install(id, &binary, &entry, &token, &mut receipt) {
            let error = redact(&error, &token);
            self.unwind(id, &binary, entry, had_previous, &error, receipt);
            return Err(error);
        }
        self.host.log(&format!(
            "[worker-sidecar] enabled background worker for connection {id}"
        ));
        Ok(self.read_status(id))
    }

    /// Uninstalls the service when `id` owns it and revokes the worker on its gateway.
    pub fn disable(&self, id: &str) -> DisableResult {
        let _serial = self.begin();
        let id = id.trim();
        let mut store = self.read();
        let mut errors = Vec::new();
        let (mut uninstalled, mut revoked) = (false, true);
        if let Some(entry) = store.connections.get(id).cloned() {
            if entry.owner {
                match self.uninstall(entry.enabled || entry.pending, None) {
                    Ok(()) => uninstalled = true,
                    Err(error) => errors.push(error),
                }
            }
            if let Err(error) = self.revoke(id, &entry.worker_id, entry.gateway_url.as_deref()) {
                revoked = false;
                errors.push(error);
            }
            // Keep the entry until the service is gone and the worker is revoked, so
            // either half can be retried.
            if uninstalled || !entry.owner {
                if revoked {
                    store.connections.remove(id);
                } else {
                    store.connections.insert(id.into(), released(entry.clone()));
                }
                if let Err(error) = store.write(self.settings.as_deref()) {
                    errors.push(error);
                }
            }
            let ok = errors.is_empty();
            return DisableResult {
                ok,
                partial_failure: !ok && (uninstalled || revoked),
                uninstalled,
                revoked,
                errors,
                status: self.read_status(id),
            };
        }
        DisableResult {
            ok: true,
            partial_failure: false,
            uninstalled,
            revoked,
            errors,
            status: self.read_status(id),
        }
    }

    /// Takes the operation lock, then records connections removed since the last call.
    fn begin(&self) -> MutexGuard<'static, ()> {
        let guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut store = self.read();
        let before = store.clone();
        store.connections.retain(|id, entry| {
            if self.host.connection_removed(id) {
                // The installed service outlives the connection until it is uninstalled.
                entry.evicted = true;
                return entry.owner;
            }
            true
        });
        if store != before
            && let Err(error) = store.write(self.settings.as_deref())
        {
            self.host.log(&format!(
                "[worker-sidecar] could not update removed connection metadata: {error}"
            ));
        }
        guard
    }

    fn read(&self) -> Store {
        Store::read(self.settings.as_deref())
    }

    fn save_entry(&self, id: &str, entry: Entry) -> Result<(), String> {
        let mut store = self.read();
        store.connections.insert(id.into(), entry);
        store.write(self.settings.as_deref())
    }

    fn find_binary(&self) -> Option<PathBuf> {
        find_worker_binary(self.hermes_home.as_deref()?)
    }

    fn read_status(&self, id: &str) -> Status {
        let store = self.read();
        let entry = store.connections.get(id);
        let owner = store.owner().map(|(owner, _)| owner.to_owned());
        Status {
            connection_id: id.into(),
            enabled: entry.is_some_and(|e| e.enabled),
            worker_id: entry.map(|e| e.worker_id.clone()),
            hub_key: entry.map(|e| e.hub_key.clone()),
            ws_url: entry.map(|e| e.ws_url.clone()),
            binary_installed: self.find_binary().is_some(),
            remote_kind: self.host.connection_kind(id),
            can_download: self.host.download_spec().is_some(),
            owner: entry.is_some_and(|e| e.owner),
            evicted: entry.is_some_and(|e| e.evicted),
            pending: entry.is_some_and(|e| e.pending),
            owned_by_other: !id.is_empty() && owner.as_deref().is_some_and(|o| o != id),
            owner_connection_id: owner,
        }
    }

    fn ensure_binary(&self) -> Result<PathBuf, String> {
        if let Some(binary) = self.find_binary() {
            return Ok(binary);
        }
        let (Some(spec), Some(home)) = (self.host.download_spec(), &self.hermes_home) else {
            return Err(
                "hermes-worker binary is not installed and no pinned release download is configured."
                    .into(),
            );
        };
        install_worker_binary(&spec, home, |url| self.host.fetch(url))
    }

    fn install(
        &self,
        id: &str,
        binary: &Path,
        entry: &Entry,
        token: &str,
        receipt: &mut Option<String>,
    ) -> Result<(), String> {
        let args = [
            "install-service".to_owned(),
            format!("--url={}", entry.ws_url),
            format!("--hub-key={}", entry.hub_key),
            format!("--worker-id={}", entry.worker_id),
            "--replace-credentials".to_owned(),
            "--json".to_owned(),
            "--token-stdin".to_owned(),
        ];
        let stdin = format!("{token}\n");
        let output = self
            .host
            .run(binary, &args, Some(&stdin), INSTALL_TIMEOUT)?;
        if output.code != 0 {
            return Err(format!(
                "Failed to install hermes-worker service (exit {}){}",
                output.code,
                detail(&output)
            ));
        }
        let worker_id = receipt.insert(parse_receipt(&output.stdout)?).clone();
        self.save_entry(
            id,
            Entry {
                enabled: true,
                pending: false,
                worker_id,
                ..entry.clone()
            },
        )
    }

    /// Undoes a failed install; whatever could not be undone stays recorded for `disable`.
    fn unwind(
        &self,
        id: &str,
        binary: &Path,
        entry: Entry,
        had_previous: bool,
        error: &str,
        receipt: Option<String>,
    ) {
        let log = |step: &str, e: &str| {
            self.host
                .log(&format!("[worker-sidecar] {step} failed for {id}: {e}"));
        };
        let uninstalled = self
            .uninstall(true, Some(binary))
            .inspect_err(|e| log("cleanup uninstall", e))
            .is_ok();
        let mut ids: Vec<String> = receipt.into_iter().collect();
        if !ids.contains(&entry.worker_id) {
            ids.push(entry.worker_id.clone());
        }
        let installed_id = ids[0].clone();
        ids.retain(|worker| {
            self.revoke(id, worker, entry.gateway_url.as_deref())
                .inspect_err(|e| log("cleanup revoke", e))
                .is_err()
        });
        let mut store = self.read();
        if uninstalled && ids.is_empty() && !had_previous {
            store.connections.remove(id);
        } else {
            let next = if uninstalled {
                Entry {
                    worker_id: ids.into_iter().next().unwrap_or(installed_id),
                    ..released(entry)
                }
            } else {
                Entry {
                    last_error: Some(error.to_owned()),
                    worker_id: installed_id,
                    ..entry
                }
            };
            store.connections.insert(id.into(), next);
        }
        if let Err(e) = store.write(self.settings.as_deref()) {
            log("cleanup metadata update", &e);
        }
    }

    fn uninstall(&self, active: bool, binary: Option<&Path>) -> Result<(), String> {
        let Some(binary) = binary.map(Path::to_owned).or_else(|| self.find_binary()) else {
            return if active {
                Err("hermes-worker binary not found; skipped service uninstall.".into())
            } else {
                Ok(())
            };
        };
        let args = ["uninstall-service".to_owned()];
        let output = self
            .host
            .run(&binary, &args, None, COMMAND_TIMEOUT)
            .map_err(|e| format!("Failed to uninstall hermes-worker service: {e}"))?;
        if output.code == 0 || service_missing(&output) {
            return Ok(());
        }
        Err(format!(
            "Failed to uninstall hermes-worker service (exit {}){}",
            output.code,
            detail(&output)
        ))
    }

    fn reclaim_removed_owner(&self, id: &str) -> Result<(), String> {
        self.uninstall(true, None)?;
        let mut store = self.read();
        if let Some(owner) = store
            .owner_other_than(id)
            .map(|(owner, _)| owner.to_owned())
            && let Some(entry) = store.connections.get_mut(&owner)
        {
            *entry = released(entry.clone());
        }
        store.write(self.settings.as_deref())
    }

    /// `worker_id` is always [`is_valid_worker_id`], so it is a safe path segment.
    fn revoke(
        &self,
        id: &str,
        worker_id: &str,
        expected_gateway: Option<&str>,
    ) -> Result<(), String> {
        let path = format!("/api/plugins/remote-workers/machines/{worker_id}/revoke");
        let res = match expected_gateway {
            Some(expected) => self.host.post_gateway_checked(id, expected, &path, None),
            None => self.host.post_gateway(id, &path, None),
        };
        res.map(|_| ())
            .map_err(|e| format!("Failed to revoke worker on gateway: {e}"))
    }
}

/// `entry` after its service was uninstalled: no owner, but still awaiting revocation.
fn released(entry: Entry) -> Entry {
    Entry {
        enabled: false,
        last_error: None,
        owner: false,
        pending: false,
        ..entry
    }
}
