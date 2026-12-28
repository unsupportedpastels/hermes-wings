//! `window.hermesDesktop.workerSidecar.{status,enable,disable}` handlers.
//!
//! Arguments are sanitized here and every gateway call is made by the host, so a
//! minted enrollment token never reaches the webview. Failures return
//! `{ ok: false, error }`; `disable` reports its own partial failures.

use crate::runtime::sanitize_error_message;
use crate::upstream::GatewayPortalUpstream;
use crate::upstream::bridge_ops::store_dir;
use crate::upstream::connection_store::{SavedConnection, load_token_in};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use wings_platform::app_log;
use wings_platform::hermes_home::resolve_desktop_hermes_home;
use wings_platform::services::worker_sidecar::{
    CommandOutput, EnableOptions, RemoteKind, SidecarHost, WORKER_SIDECAR_SETTINGS_FILE,
    WorkerSidecar, gateway_mismatch_error, run_worker_command,
};
use wings_protocol::api::Connection;
use wings_protocol::credentials::normalize_base_url;
use wings_protocol::http_proxy::{HttpProxyClient, ProxyRequest};

type Rx = async_channel::Receiver<Value>;
type Run = fn(&Path, &[String], Option<&str>, Duration) -> Result<CommandOutput, String>;

/// Calls wait for each other in the manager, so bound how many can queue up.
const MAX_PENDING: usize = 8;
static PENDING: AtomicUsize = AtomicUsize::new(0);

struct Slot;

impl Slot {
    fn acquire() -> Option<Self> {
        let bump = |n| (n < MAX_PENDING).then_some(n + 1);
        PENDING
            .try_update(Ordering::AcqRel, Ordering::Acquire, bump)
            .ok()
            .map(|_| Self)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        PENDING.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Clone, Copy)]
enum Method {
    Status,
    Enable,
    Disable,
}

/// Signature of the hook `bridge_ops::try_spawn_blocking_bridge_call` falls back to.
type Hook = fn(&Arc<GatewayPortalUpstream>, &str, &[Value]) -> Option<Rx>;
const _: Hook = try_spawn;

/// Runs a `workerSidecar.*` call on its own thread (an install can take minutes), or
/// returns `None` for any other method.
pub(crate) fn try_spawn(
    up: &Arc<GatewayPortalUpstream>,
    method: &str,
    args: &[Value],
) -> Option<Rx> {
    let method = match method {
        "workerSidecar.status" => Method::Status,
        "workerSidecar.enable" => Method::Enable,
        "workerSidecar.disable" => Method::Disable,
        _ => return None,
    };
    let (tx, rx) = async_channel::bounded(1);
    let Some(slot) = Slot::acquire() else {
        let _ = tx.try_send(err("Too many background worker requests are pending."));
        return Some(rx);
    };
    let (up, args, failed) = (Arc::clone(up), args.to_vec(), tx.clone());
    let spawned = std::thread::Builder::new()
        .name("wings-worker-sidecar".into())
        .spawn(move || {
            let home = resolve_desktop_hermes_home();
            let value = dispatch(&up, method, &args, home, run_worker_command);
            drop(slot);
            let _ = tx.send_blocking(value);
        });
    if spawned.is_err() {
        let _ = failed.try_send(err("Cannot start the background worker request."));
    }
    Some(rx)
}

fn dispatch(
    up: &GatewayPortalUpstream,
    method: Method,
    args: &[Value],
    hermes_home: Option<PathBuf>,
    run: Run,
) -> Value {
    let id = args.first().and_then(Value::as_str).unwrap_or("").trim();
    if id.chars().any(char::is_control) {
        return err("Connection id contains invalid characters.");
    }
    let settings = store_dir(up).map(|dir| dir.join(WORKER_SIDECAR_SETTINGS_FILE));
    let sidecar = WorkerSidecar::new(Host { up, run }, settings, hermes_home);
    let result = match method {
        Method::Status => serde_json::to_value(sidecar.status(id)),
        Method::Enable => match sidecar.enable(id, &enable_options(args.get(1))) {
            Ok(status) => serde_json::to_value(status),
            Err(e) => return err(&e),
        },
        Method::Disable => {
            let mut result = sidecar.disable(id);
            for e in &mut result.errors {
                *e = sanitize_error_message(e, &[]);
            }
            serde_json::to_value(result)
        }
    };
    result.unwrap_or_else(|e| err(&e.to_string()))
}

fn err(msg: &str) -> Value {
    json!({ "ok": false, "error": sanitize_error_message(msg, &[]) })
}

/// Keeps only well-typed options; anything else reads as not given.
fn enable_options(raw: Option<&Value>) -> EnableOptions {
    let text = |key: &str| raw?.get(key)?.as_str();
    EnableOptions {
        label: text("label")
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .map(str::to_owned),
        // `remote` is a saved-connection kind, not a value the Portal may pass.
        remote_kind: text("remoteKind")
            .filter(|kind| *kind != "remote")
            .and_then(RemoteKind::parse),
        force_reclaim: raw.and_then(|v| v.get("forceReclaim")) == Some(&Value::Bool(true)),
    }
}

struct Host<'a> {
    up: &'a GatewayPortalUpstream,
    run: Run,
}

impl Host<'_> {
    fn saved(&self, id: &str) -> Option<SavedConnection> {
        self.up.with_store(|store| store.get(id))
    }

    /// The live client when it already serves this gateway, else one from the saved credential.
    fn client(&self, id: &str, expected_gateway: Option<&str>) -> Result<HttpProxyClient, String> {
        let saved = self.saved(id).ok_or("Connection not found.")?;
        let base = normalize_base_url(&saved.url);
        if let Some(expected) = expected_gateway {
            let expected = normalize_base_url(expected);
            if expected.is_empty() || base != expected {
                return Err(gateway_mismatch_error(id, &expected, &base));
            }
        }
        if !matches!(saved.kind.as_str(), "remote" | "cloud") {
            return Err("Background workers are not available for this connection type.".into());
        }
        let oauth = saved.auth_mode == "oauth";
        if let Some(active) = self.up.http_client()
            && normalize_base_url(&active.connection().url) == base
            && active.connection().oauth == oauth
        {
            return Ok(active);
        }
        let token = load_token_in(store_dir(self.up).as_deref(), &saved.url, oauth);
        HttpProxyClient::new(Connection {
            url: saved.url,
            token: token.unwrap_or_default(),
            oauth,
            profile: saved.profile,
        })
        .map_err(|e| e.to_string())
    }

    fn post_with_client(
        client: &HttpProxyClient,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, String> {
        let response = client
            .forward(&ProxyRequest {
                method: "POST".into(),
                path: path.into(),
                content_type: body.is_some().then(|| "application/json".into()),
                body: body.map_or_else(Vec::new, |v| v.to_string().into_bytes()),
                ..ProxyRequest::default()
            })
            .map_err(|e| e.to_string())?;
        let json = serde_json::from_slice(&response.body).unwrap_or(Value::Null);
        if (200..300).contains(&response.status) {
            return Ok(json);
        }
        let status = format!("Gateway returned status {}", response.status);
        Err(match json.get("detail").and_then(Value::as_str) {
            Some(detail) => {
                let secret = client.connection().token.as_str();
                let detail: String = detail.chars().take(300).collect();
                format!("{status}: {}", sanitize_error_message(&detail, &[secret]))
            }
            None => status,
        })
    }
}

impl SidecarHost for Host<'_> {
    fn connection_kind(&self, id: &str) -> Option<RemoteKind> {
        RemoteKind::parse(&self.saved(id)?.kind)
    }

    fn connection_url(&self, id: &str) -> Option<String> {
        self.saved(id).map(|saved| saved.url)
    }

    fn connection_removed(&self, id: &str) -> bool {
        self.up
            .with_store(|store| store.get(id).is_none() && store.load_error().is_none())
    }

    fn post_gateway(&self, id: &str, path: &str, body: Option<Value>) -> Result<Value, String> {
        let client = self.client(id, None)?;
        Self::post_with_client(&client, path, body)
    }

    fn post_gateway_checked(
        &self,
        id: &str,
        expected_gateway_url: &str,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, String> {
        let client = self.client(id, Some(expected_gateway_url))?;
        Self::post_with_client(&client, path, body)
    }

    fn run(
        &self,
        binary: &Path,
        args: &[String],
        stdin: Option<&str>,
        timeout: Duration,
    ) -> Result<CommandOutput, String> {
        (self.run)(binary, args, stdin, timeout)
    }

    fn log(&self, line: &str) {
        if let Some(dir) = app_log::log_dir().filter(|_| !crate::live_bridge::os_denied()) {
            let _ = app_log::append_line_in(&dir, &sanitize_error_message(line, &[]));
        }
    }
}

#[cfg(test)]
#[path = "bridge_ops_worker_sidecar_tests.rs"]
mod tests;
