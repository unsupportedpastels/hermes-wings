//! Single-use ticket store and strict loopback `GET /__wings_plugin_source`
//! handler for serving validated desktop plugin ESM source files.
//!
//! Tickets are 256-bit CSPRNG tokens encoded as unpadded base64url, stored only
//! as SHA-256 digests (`TicketDigest`), compared in constant time via `ct_eq`,
//! removed atomically on first consumption, expired after 30 seconds by default,
//! and capped at a bounded active entry count.

use std::collections::HashMap;
use std::fmt;
// wings:loopback-only
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use rand::TryRngCore;
use rand::rngs::OsRng;

use super::encode_base64_url_nopad;
use super::http::{ParsedRequest, is_http_token};
use super::server::{
    parse_zero_body, read_regular_capped, write_json_error, write_resp, write_status_opt,
};
use super::tickets::{
    DEFAULT_TICKET_TTL, TICKET_BYTE_LEN, TicketDigest, WsTicketError, ticket_digest,
};
use super::ws_proxy::single_header;

/// Reserved loopback path serving desktop plugin source files by ticket header.
pub const PLUGIN_SOURCE_PATH: &str = "/__wings_plugin_source";

/// Request header carrying the single-use plugin source ticket (never in URLs).
pub const PLUGIN_TICKET_HEADER: &str = "x-wings-plugin-ticket";

/// Default upper bound on concurrently stored unconsumed plugin source tickets.
pub const DEFAULT_MAX_PLUGIN_TICKETS: usize = 64;

/// Maximum plugin source file size served over loopback (16 MiB).
pub const PLUGIN_SOURCE_MAX_BYTES: u64 = 16 * 1024 * 1024;

const PLUGIN_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const UTF8_BOM: &[u8; 3] = b"\xEF\xBB\xBF";

/// Validated plugin source metadata bound to a single-use download ticket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginSourceEntry {
    /// Canonical filesystem path of the validated regular plugin source file.
    pub canonical_path: PathBuf,
    /// Validated file length in bytes recorded when the ticket was minted.
    pub byte_size: u64,
}

struct StoredPluginTicket {
    expires_at: Instant,
    entry: PluginSourceEntry,
}

/// Thread-safe, bounded store for single-use `GET /__wings_plugin_source` tickets.
pub struct PluginSourceTicketStore {
    ttl: Duration,
    max_entries: usize,
    entries: Mutex<HashMap<TicketDigest, StoredPluginTicket>>,
}

impl Default for PluginSourceTicketStore {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for PluginSourceTicketStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PluginSourceTicketStore")
            .field("active_count", &self.len())
            .finish()
    }
}

impl PluginSourceTicketStore {
    /// Creates a store with [`DEFAULT_TICKET_TTL`] (30 s) and
    /// [`DEFAULT_MAX_PLUGIN_TICKETS`] (64).
    pub fn new() -> Self {
        Self::with_limits(DEFAULT_TICKET_TTL, DEFAULT_MAX_PLUGIN_TICKETS)
    }

    /// Creates a store with explicit TTL and bounded active entry cap.
    pub fn with_limits(ttl: Duration, max_entries: usize) -> Self {
        Self {
            ttl,
            max_entries,
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// Configured TTL applied to newly minted tickets.
    pub const fn ttl(&self) -> Duration {
        self.ttl
    }

    /// Configured maximum number of active tickets held at once.
    pub const fn max_entries(&self) -> usize {
        self.max_entries
    }

    /// Current number of stored tickets (including any not yet purged).
    pub fn len(&self) -> usize {
        self.entries
            .lock()
            .map(|guard| guard.len())
            .unwrap_or_else(|poisoned| poisoned.into_inner().len())
    }

    /// Returns `true` when no tickets are stored.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Mints a new single-use 256-bit ticket bound to `canonical_path` and `byte_size`.
    pub fn mint(&self, canonical_path: PathBuf, byte_size: u64) -> Result<String, WsTicketError> {
        self.mint_at(canonical_path, byte_size, Instant::now())
    }

    /// Deterministic variant of [`Self::mint`] accepting `now`.
    pub fn mint_at(
        &self,
        canonical_path: PathBuf,
        byte_size: u64,
        now: Instant,
    ) -> Result<String, WsTicketError> {
        if self.max_entries == 0 {
            return Err(WsTicketError::CapacityExceeded);
        }
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.retain(|_, stored| now < stored.expires_at);
        if guard.len() >= self.max_entries {
            return Err(WsTicketError::CapacityExceeded);
        }
        let mut raw = [0u8; TICKET_BYTE_LEN];
        OsRng
            .try_fill_bytes(&mut raw)
            .map_err(|_| WsTicketError::RngFailed)?;
        let token = encode_base64_url_nopad(&raw);
        let digest = ticket_digest(&token);
        guard.insert(
            digest,
            StoredPluginTicket {
                expires_at: now + self.ttl,
                entry: PluginSourceEntry {
                    canonical_path,
                    byte_size,
                },
            },
        );
        Ok(token)
    }

    /// Atomically consumes `token` at the current time, returning its entry once.
    pub fn consume(&self, token: &str) -> Result<PluginSourceEntry, WsTicketError> {
        self.consume_at(token, Instant::now())
    }

    /// Deterministic variant of [`Self::consume`] accepting `now`.
    pub fn consume_at(
        &self,
        token: &str,
        now: Instant,
    ) -> Result<PluginSourceEntry, WsTicketError> {
        let trimmed = token.trim();
        if trimmed.is_empty() {
            return Err(WsTicketError::Missing);
        }
        let digest = ticket_digest(trimmed);
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(stored) = guard.remove(&digest) else {
            return Err(WsTicketError::InvalidOrReplayed);
        };
        if now >= stored.expires_at {
            return Err(WsTicketError::Expired);
        }
        Ok(stored.entry)
    }

    /// Clears all outstanding unconsumed tickets.
    pub fn revoke_all(&self) {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.clear();
    }
}

pub(super) fn handle_plugin_source(
    stream: &mut TcpStream, // wings:loopback-only
    req: &ParsedRequest,
    tickets: &PluginSourceTicketStore,
    is_head: bool,
) {
    if req.method != "GET" {
        let _ = write_status_opt(
            stream,
            405,
            "Method Not Allowed",
            Some("Allow: GET"),
            is_head,
        );
        return;
    }
    if let Err(code) = parse_zero_body(&req.headers) {
        let label = if code == 413 {
            "payload_too_large"
        } else {
            "bad_request"
        };
        let _ = write_json_error(stream, code, label);
        return;
    }
    if !validate_plugin_fetch_headers(&req.headers) {
        let _ = write_json_error(stream, 403, "forbidden");
        return;
    }
    let Some(token) =
        single_header(&req.headers, PLUGIN_TICKET_HEADER).filter(|t| is_http_token(t))
    else {
        let _ = write_json_error(stream, 403, "forbidden");
        return;
    };
    let Ok(entry) = tickets.consume(token) else {
        let _ = write_json_error(stream, 403, "forbidden");
        return;
    };
    if entry.byte_size > PLUGIN_SOURCE_MAX_BYTES {
        let _ = write_json_error(stream, 413, "payload_too_large");
        return;
    }
    #[cfg(windows)]
    if let Err(code) = reject_windows_reparse_point(&entry.canonical_path) {
        let label = if code == 404 {
            "not_found"
        } else {
            "forbidden"
        };
        let _ = write_json_error(stream, code, label);
        return;
    }
    let raw = match read_regular_capped(&entry.canonical_path, PLUGIN_SOURCE_MAX_BYTES) {
        Ok(bytes) => bytes,
        Err(403) => {
            let _ = write_json_error(stream, 403, "forbidden");
            return;
        }
        Err(413) => {
            let _ = write_json_error(stream, 413, "payload_too_large");
            return;
        }
        Err(_) => {
            let _ = write_json_error(stream, 404, "not_found");
            return;
        }
    };
    let body = raw.strip_prefix(UTF8_BOM).unwrap_or(&raw);
    let _ = stream.set_write_timeout(Some(PLUGIN_WRITE_TIMEOUT));
    let _ = write_resp(
        stream,
        (200, "OK"),
        "text/plain; charset=utf-8",
        "Cache-Control: no-store\r\n",
        body,
        false,
    );
}

fn validate_plugin_fetch_headers(headers: &[(String, String)]) -> bool {
    for (name, value) in headers {
        match name.as_str() {
            "sec-fetch-site" if value != "same-origin" => return false,
            "sec-fetch-mode" if value == "navigate" => return false,
            "sec-fetch-dest" if value != "empty" => return false,
            _ => {}
        }
    }
    true
}

#[cfg(windows)]
fn reject_windows_reparse_point(path: &std::path::Path) -> Result<(), u16> {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    let meta = std::fs::symlink_metadata(path).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            404u16
        } else {
            403u16
        }
    })?;
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(403);
    }
    Ok(())
}
