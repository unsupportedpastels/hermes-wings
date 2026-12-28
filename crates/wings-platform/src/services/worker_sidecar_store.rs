//! Enrollment metadata for the optional `hermes-worker` sidecar, kept per gateway
//! connection in `worker-sidecar.json` (owner-only). It uses its own `workerId`,
//! separate from the device bridge, and never holds an enrollment token.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::Path;
use wings_protocol::credentials::normalize_base_url;

/// File name of the sidecar metadata inside the app config directory.
pub const WORKER_SIDECAR_SETTINGS_FILE: &str = "worker-sidecar.json";
const MAX_STORE_BYTES: u64 = 256 * 1024;

/// One connection's enrollment. At most one entry owns the installed service.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub enabled: bool,
    /// The connection was removed while it still owned the service.
    #[serde(default, skip_serializing_if = "is_false")]
    pub evicted: bool,
    /// Normalized gateway base URL recorded at enrollment, separate from `ws_url`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway_url: Option<String>,
    pub hub_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub owner: bool,
    /// An install started and has not been confirmed or fully unwound.
    #[serde(default, skip_serializing_if = "is_false")]
    pub pending: bool,
    pub worker_id: String,
    pub ws_url: String,
}

/// All known enrollments keyed by connection id.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Store {
    pub connections: BTreeMap<String, Entry>,
}

fn is_false(value: &bool) -> bool {
    !value
}

/// `[A-Za-z0-9_-]{1,128}`.
pub fn is_valid_worker_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// First of `keys` holding a non-blank string, trimmed.
pub(super) fn text(rec: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter()
        .filter_map(|k| rec.get(*k)?.as_str())
        .map(str::trim)
        .find(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Normalizes a gateway base URL for enrollment identity, stripping credentials/query/fragment.
pub(super) fn normalized_gateway_url(raw: &str) -> Option<String> {
    let norm = normalize_base_url(raw);
    (!norm.is_empty()).then_some(norm)
}

fn parse_entry(raw: &Value) -> Option<Entry> {
    let rec = raw.as_object()?;
    let flag = |k: &str| rec.get(k).and_then(Value::as_bool) == Some(true);
    Some(Entry {
        enabled: flag("enabled"),
        evicted: flag("evicted"),
        gateway_url: text(rec, &["gatewayUrl"])
            .as_deref()
            .and_then(normalized_gateway_url),
        hub_key: text(rec, &["hubKey"])?,
        last_error: text(rec, &["lastError"]),
        owner: flag("owner"),
        pending: flag("pending"),
        worker_id: text(rec, &["workerId"]).filter(|id| is_valid_worker_id(id))?,
        ws_url: text(rec, &["wsUrl"])?,
    })
}

impl Store {
    /// Reads `file`; a missing or malformed file, or entry, reads as absent.
    pub fn read(file: Option<&Path>) -> Self {
        let raw: Option<Value> = file
            .and_then(|f| crate::app_log::read_regular_limited(f, MAX_STORE_BYTES).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok());
        let connections = raw
            .as_ref()
            .and_then(|v| v.get("connections")?.as_object())
            .into_iter()
            .flatten()
            .filter(|(id, _)| !id.is_empty())
            .filter_map(|(id, value)| Some((id.clone(), parse_entry(value)?)))
            .collect();
        Self { connections }
    }

    /// Atomically replaces `file` with owner-only permissions.
    pub fn write(&self, file: Option<&Path>) -> Result<(), String> {
        let file = file.ok_or("Config directory unavailable.")?;
        let body = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        crate::app_log::atomic_write_0600(file, &body)
            .map_err(|e| format!("Could not save background worker settings: {e}"))
    }

    /// The connection that owns the installed service, if any.
    pub fn owner(&self) -> Option<(&str, &Entry)> {
        self.owner_other_than("")
    }

    /// The owning connection unless it is `id`.
    pub fn owner_other_than(&self, id: &str) -> Option<(&str, &Entry)> {
        self.connections
            .iter()
            .find(|(key, entry)| key.as_str() != id && entry.owner)
            .map(|(key, entry)| (key.as_str(), entry))
    }
}
