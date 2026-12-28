//! Local canonical gateway endpoint validation, `gateway ensure --json` parsing,
//! and same-user control-socket ticket minting.
//!
//! Mirrors `apps/desktop/electron/local-gateway.ts` (baseline `6ecdb1f`):
//! - Loopback-only (`127.0.0.1` / `[::1]`), bare-origin, `runtime_protocol == 1`,
//!   `session-authority-v1` endpoints.
//! - One-use tickets minted over the owner-only Unix domain control socket
//!   (`gateway.sock` or SHA-256-verified `gateway.sock.path`), never stored on
//!   disk or passed on command lines. On Windows the installed Hermes mints them
//!   (`local_gateway_bridge.rs`).

use crate::api::Connection;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use url::{Host, Url};

#[cfg(any(windows, test))]
#[path = "local_gateway_bridge.rs"]
mod bridge;
#[cfg(any(windows, test))]
pub use bridge::use_ticket_runtime;

const SESSION_AUTHORITY_CAP: &str = "session-authority-v1";
const RESTART_WAIT_REASON: &str = "restart_wait";
const EXPECTED_PROTOCOL: u32 = 1;
const MAX_TICKET_LEN: usize = 256;
/// Disconnect reason when no ticket could be minted because the gateway's owner is gone.
pub const LOCAL_TICKET_FAILED: &str = "Local gateway ticket bootstrap failed";
const MAX_TICKET_RESPONSE_BYTES: usize = 64 * 1024;
#[cfg(unix)]
const TICKET_IO_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Validated descriptor published by `hermes gateway ensure --json`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct LocalGatewayEndpoint {
    pub profile_id: String,
    pub instance_id: String,
    #[serde(default)]
    pub authority_epoch: u64,
    pub runtime_protocol: u32,
    pub api_origin: String,
    #[serde(default)]
    pub supervisor: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub control_home: Option<String>,
    /// Effective UID required to own the home directory and control socket on Unix.
    /// Populated by the caller; if `None` on Unix, ticket minting fails closed.
    #[serde(skip)]
    pub expected_uid: Option<u32>,
}

/// The installed Hermes' own Python and the folder its modules are in.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TicketRuntime {
    pub python: std::path::PathBuf,
    pub root: std::path::PathBuf,
}

/// Parsed outcome of a successful (attachable) `hermes gateway ensure --json` call.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EnsureOutcome {
    pub endpoint: LocalGatewayEndpoint,
    pub draining_restart_wait: bool,
}

/// Purpose requested when minting a one-use local gateway ticket.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TicketPurpose {
    Interactive,
    NativeHttp,
    NativeProfileCreate,
    NativeProfileRegistry,
}

impl TicketPurpose {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Interactive => "interactive",
            Self::NativeHttp => "native-http",
            Self::NativeProfileCreate => "native-profile-create",
            Self::NativeProfileRegistry => "native-profile-registry",
        }
    }
}

static ACTIVE_LOCAL_GATEWAY: OnceLock<Mutex<Option<LocalGatewayEndpoint>>> = OnceLock::new();

fn slot() -> &'static Mutex<Option<LocalGatewayEndpoint>> {
    ACTIVE_LOCAL_GATEWAY.get_or_init(|| Mutex::new(None))
}

/// Registers (or clears) the active local canonical gateway descriptor used for
/// per-dial WebSocket tickets and per-request native HTTP tickets.
pub fn register_local_gateway(endpoint: Option<LocalGatewayEndpoint>) {
    *slot().lock().unwrap_or_else(|e| e.into_inner()) = endpoint;
}

/// Held by tests that register a gateway, since the slot is shared by the whole process.
#[cfg(test)]
pub(crate) fn test_slot() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Clears any registered local canonical gateway descriptor.
pub fn clear_local_gateway() {
    #[cfg(any(windows, test))]
    bridge::close();
    register_local_gateway(None);
}

/// Returns the currently registered local canonical gateway descriptor, if any.
pub fn registered_local_gateway() -> Option<LocalGatewayEndpoint> {
    slot().lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Clears the registered local gateway when `url` targets a different origin.
pub fn clear_if_origin_differs(url: &str) {
    let mut guard = slot().lock().unwrap_or_else(|e| e.into_inner());
    let keep = guard
        .as_ref()
        .is_some_and(|ep| same_origin(&ep.api_origin, url));
    if !keep {
        *guard = None;
        #[cfg(any(windows, test))]
        bridge::close();
    }
}

fn same_origin(origin_a: &str, raw_b: &str) -> bool {
    let (Ok(a), Ok(b)) = (Url::parse(origin_a.trim()), Url::parse(raw_b.trim())) else {
        return false;
    };
    let scheme_ok = matches!(
        (a.scheme(), b.scheme()),
        ("http" | "ws", "http" | "ws") | ("https" | "wss", "https" | "wss")
    );
    scheme_ok && a.host() == b.host() && a.port_or_known_default() == b.port_or_known_default()
}

/// Returns `true` when `url` is the registered local canonical gateway.
pub fn is_registered_local(url: &str) -> bool {
    lookup_for_url(url).is_some()
}

fn lookup_for_url(url: &str) -> Option<LocalGatewayEndpoint> {
    let guard = slot().lock().unwrap_or_else(|e| e.into_inner());
    let ep = guard.as_ref()?;
    same_origin(&ep.api_origin, url).then(|| ep.clone())
}

/// Validates that `endpoint` is a loopback-only, bare-origin, protocol-v1
/// `session-authority-v1` gateway descriptor. Returns the canonical origin.
pub fn assert_local_gateway_endpoint(endpoint: &LocalGatewayEndpoint) -> Result<String, String> {
    let reject = || "Invalid local gateway endpoint".to_owned();
    let origin = Url::parse(endpoint.api_origin.trim()).map_err(|_| reject())?;
    if !matches!(origin.scheme(), "http" | "https") {
        return Err(reject());
    }
    let loopback = match origin.host() {
        Some(Host::Ipv4(ip)) => ip == Ipv4Addr::LOCALHOST,
        Some(Host::Ipv6(ip)) => ip == Ipv6Addr::LOCALHOST,
        _ => false,
    };
    if !loopback
        || !origin.username().is_empty()
        || origin.password().is_some()
        || origin.path() != "/"
        || origin.query().is_some()
        || origin.fragment().is_some()
        || origin.port().is_none()
        || endpoint.runtime_protocol != EXPECTED_PROTOCOL
        || endpoint.instance_id.trim().is_empty()
        || endpoint.profile_id.trim().is_empty()
        || !endpoint
            .capabilities
            .iter()
            .any(|c| c == SESSION_AUTHORITY_CAP)
    {
        return Err(reject());
    }
    Ok(origin.origin().ascii_serialization())
}

fn last_non_empty_line(text: &str) -> Option<&str> {
    text.lines().map(str::trim).rfind(|l| !l.is_empty())
}

/// Parses and validates `hermes gateway ensure --json` output, matching
/// `parseGatewayEnsureOutput` and `ensureLocalGateway` in `local-gateway.ts`.
pub fn parse_gateway_ensure_output(
    code: i32,
    stdout: &str,
    stderr: &str,
) -> Result<EnsureOutcome, String> {
    let parsed: Option<Value> = serde_json::from_str(stdout.trim())
        .ok()
        .filter(Value::is_object);
    let Some(payload) = parsed else {
        let reason = last_non_empty_line(stderr)
            .map(|r| format!(": {r}"))
            .unwrap_or_default();
        return Err(format!(
            "hermes gateway ensure produced no result (exit {code}){reason}. Update Hermes or check the profile, then retry."
        ));
    };

    let state = payload
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let reason_code = payload
        .get("reason_code")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let endpoint_val = payload.get("endpoint").filter(|v| v.is_object());
    let restart_wait =
        state == "draining" && reason_code == RESTART_WAIT_REASON && endpoint_val.is_some();

    if !restart_wait && (code != 0 || state != "ready") {
        let detail = payload
            .get("detail")
            .and_then(Value::as_str)
            .and_then(|d| d.trim().lines().next())
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .map(|d| format!(" {d}."))
            .unwrap_or_else(|| {
                last_non_empty_line(stderr)
                    .map(|r| format!(" {r}."))
                    .unwrap_or_default()
            });
        let recovery = if reason_code == "update_paused" {
            "restart"
        } else {
            "status"
        };
        let state_lbl = if state.is_empty() {
            "inaccessible"
        } else {
            state
        };
        let reason_lbl = if reason_code.is_empty() {
            "ensure_failed"
        } else {
            reason_code
        };
        return Err(format!(
            "Gateway {state_lbl} ({reason_lbl}).{detail} Use hermes gateway {recovery} for recovery."
        ));
    }

    let raw_ep = endpoint_val
        .cloned()
        .ok_or_else(|| "Invalid local gateway endpoint".to_owned())?;
    let mut endpoint: LocalGatewayEndpoint =
        serde_json::from_value(raw_ep).map_err(|_| "Invalid local gateway endpoint".to_owned())?;
    let canonical_origin = assert_local_gateway_endpoint(&endpoint)?;
    endpoint.api_origin = canonical_origin;
    Ok(EnsureOutcome {
        endpoint,
        draining_restart_wait: restart_wait,
    })
}

/// Maps a native REST `(path, method)` to its required local gateway ticket purpose,
/// matching `nativeGrantPurpose` in `local-gateway.ts`.
pub fn native_grant_purpose(path: &str, method: &str) -> TicketPurpose {
    let verb = method.to_ascii_uppercase();
    let trimmed = path.trim_end_matches('/');
    if verb == "POST" && trimmed == "/api/profiles" {
        return TicketPurpose::NativeProfileCreate;
    }
    if let Some(suffix) = trimmed.strip_prefix("/api/profiles/")
        && !suffix.is_empty()
        && !suffix.contains('/')
        && matches!(verb.as_str(), "PATCH" | "DELETE")
    {
        let is_collection = matches!(
            (suffix, verb.as_str()),
            ("active" | "import" | "sessions", _)
        );
        if !is_collection {
            return TicketPurpose::NativeProfileRegistry;
        }
    }
    TicketPurpose::NativeHttp
}

fn is_safe_profile_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphanumeric()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn is_safe_ticket(ticket: &str) -> bool {
    !ticket.is_empty()
        && ticket.len() <= MAX_TICKET_LEN
        && ticket
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

/// The home a request is for, and the home whose gateway mints its ticket.
fn routed_profile_home(
    endpoint: &LocalGatewayEndpoint,
    routed_profile: Option<&str>,
) -> Result<(String, String), String> {
    let base_home = endpoint.profile_id.clone();
    let control_home = endpoint
        .control_home
        .clone()
        .unwrap_or_else(|| base_home.clone());
    let Some(prof) = routed_profile.map(str::trim).filter(|p| !p.is_empty()) else {
        return Ok((base_home, control_home));
    };
    if prof == "current" {
        return Ok((base_home, control_home));
    }
    let own_path = Path::new(&base_home);
    let is_named = own_path
        .parent()
        .and_then(Path::file_name)
        .and_then(|n| n.to_str())
        == Some("profiles");
    let own_name = if is_named {
        own_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("default")
    } else {
        "default"
    };
    if prof == own_name {
        return Ok((base_home, control_home));
    }
    if !is_safe_profile_name(prof) {
        return Err("Invalid profile route".to_owned());
    }
    let root = if is_named {
        own_path
            .parent()
            .and_then(Path::parent)
            .ok_or_else(|| "Invalid profile route".to_owned())?
    } else {
        own_path
    };
    let target = if prof == "default" {
        root.to_path_buf()
    } else {
        root.join("profiles").join(prof)
    };
    // Windows answers in the `\\?\` form, which the gateway does not use; Hermes resolves it there.
    let resolved =
        std::fs::canonicalize(&target).map_err(|_| format!("Profile '{prof}' does not exist"))?;
    let resolved = if cfg!(windows) { target } else { resolved };
    Ok((resolved.to_string_lossy().into_owned(), control_home))
}

#[cfg(unix)]
mod unix_mint {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::fs;
    use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    use std::os::unix::net::UnixStream;
    use std::path::PathBuf;

    #[derive(Clone, Copy)]
    enum NodeKind {
        Home,
        Directory,
        File,
        Socket,
    }

    fn shell_quote(path: &Path) -> String {
        let s = path.to_string_lossy();
        format!("'{}'", s.replace('\'', "'\\''"))
    }

    fn check_private_node(path: &Path, kind: NodeKind, expected_uid: u32) -> Result<bool, String> {
        let meta = fs::symlink_metadata(path).map_err(|e| match e.kind() {
            ErrorKind::NotFound | ErrorKind::NotADirectory => {
                "Gateway ticket control socket missing".to_owned()
            }
            _ => format!("Unsafe gateway control path: {}", shell_quote(path)),
        })?;
        let ft = meta.file_type();
        let valid = match kind {
            NodeKind::Home | NodeKind::Directory => ft.is_dir(),
            NodeKind::File => ft.is_file(),
            NodeKind::Socket => ft.is_socket(),
        };
        let quoted = shell_quote(path);
        if !valid {
            return Err(match kind {
                NodeKind::Home => {
                    format!("Unsafe gateway control path: profile home {quoted} is not a directory")
                }
                NodeKind::Directory => format!(
                    "Unsafe gateway control path: {quoted} is not a directory: remove it, then run hermes gateway restart"
                ),
                NodeKind::File => format!(
                    "Unsafe gateway control path: {quoted} is not a regular file: remove it, then run hermes gateway restart"
                ),
                NodeKind::Socket => format!(
                    "Unsafe gateway control path: {quoted} is not a socket: remove it, then run hermes gateway restart"
                ),
            });
        }
        if meta.uid() != expected_uid {
            return Err(format!(
                "Unsafe gateway control path: {quoted} is owned by uid {}, not this user (uid {expected_uid})",
                meta.uid()
            ));
        }
        let mode = meta.mode() & 0o777;
        match kind {
            NodeKind::Home => {
                if mode & 0o002 != 0 {
                    return Err(format!(
                        "Unsafe gateway control path: profile home {quoted} is writable by other users (mode {mode:o}): run chmod o-w {quoted}"
                    ));
                }
                Ok(mode & 0o020 != 0)
            }
            NodeKind::Directory | NodeKind::File | NodeKind::Socket => {
                if mode & 0o077 != 0 {
                    return Err(format!(
                        "Unsafe gateway control path: {quoted} is accessible to other users (mode {mode:o}): run chmod go-rwx {quoted}"
                    ));
                }
                Ok(false)
            }
        }
    }

    fn resolve_control_socket(control_home: &str, expected_uid: u32) -> Result<PathBuf, String> {
        let base = Path::new(control_home);
        let direct = base.join("gateway.sock");
        match fs::symlink_metadata(&direct) {
            Ok(_) => {
                check_private_node(&direct, NodeKind::Socket, expected_uid)?;
                return Ok(direct);
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(_) => return Err("Gateway ticket bootstrap failed".to_owned()),
        }
        let pointer = base.join("gateway.sock.path");
        check_private_node(&pointer, NodeKind::File, expected_uid)?;
        let raw = fs::read_to_string(&pointer)
            .map_err(|_| "Invalid gateway control pointer".to_owned())?;
        let target = PathBuf::from(raw.trim());
        let digest = Sha256::digest(control_home.as_bytes());
        let hash16: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
        let expected_dir = format!("hermes-gw-{hash16}");
        let dir_ok = target
            .parent()
            .and_then(Path::file_name)
            .and_then(|n| n.to_str())
            == Some(expected_dir.as_str());
        let file_ok = target.file_name().and_then(|n| n.to_str()) == Some("control.sock");
        if !target.is_absolute() || !dir_ok || !file_ok {
            return Err("Invalid gateway control pointer".to_owned());
        }
        if let Some(parent) = target.parent() {
            check_private_node(parent, NodeKind::Directory, expected_uid)?;
        }
        check_private_node(&target, NodeKind::Socket, expected_uid)?;
        Ok(target)
    }

    pub(super) fn mint(
        endpoint: &LocalGatewayEndpoint,
        purpose: TicketPurpose,
        routed_profile: Option<&str>,
    ) -> Result<String, String> {
        assert_local_gateway_endpoint(endpoint)?;
        let expected_uid = endpoint
            .expected_uid
            .ok_or_else(|| "Gateway ticket uid check unavailable".to_owned())?;
        let (home, control_home) = routed_profile_home(endpoint, routed_profile)?;
        let mut group_writable = Vec::new();
        for dir_str in [&home, &control_home] {
            let dir = Path::new(dir_str);
            let canonical =
                fs::canonicalize(dir).map_err(|_| "Noncanonical gateway profile".to_owned())?;
            if canonical != dir {
                return Err("Noncanonical gateway profile".to_owned());
            }
            if check_private_node(dir, NodeKind::Home, expected_uid)?
                && !group_writable.iter().any(|p: &String| p == dir_str)
            {
                group_writable.push(dir_str.clone());
            }
        }
        if !group_writable.is_empty() {
            let quoted = group_writable
                .iter()
                .map(|p| shell_quote(Path::new(p)))
                .collect::<Vec<_>>()
                .join(" ");
            return Err(format!(
                "Unsafe gateway control path: profile home is group-writable and this build cannot verify the group is private: run chmod g-w {quoted}"
            ));
        }

        let socket_path = resolve_control_socket(&control_home, expected_uid)?;
        let mut stream = UnixStream::connect(&socket_path)
            .map_err(|_| "Gateway ticket bootstrap failed".to_owned())?;
        let _ = stream.set_read_timeout(Some(TICKET_IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(TICKET_IO_TIMEOUT));

        let mut params = serde_json::json!({
            "profile_id": home,
            "instance_id": endpoint.instance_id,
            "purpose": purpose.as_str(),
        });
        if purpose == TicketPurpose::Interactive
            && let Some(obj) = params.as_object_mut()
        {
            obj.insert("scope".to_owned(), Value::String("host".to_owned()));
        }
        let req = serde_json::json!({
            "protocol": EXPECTED_PROTOCOL,
            "id": 1,
            "verb": "session-ticket",
            "params": params,
        });
        let mut line =
            serde_json::to_string(&req).map_err(|_| "Gateway ticket encode failed".to_owned())?;
        line.push('\n');
        stream
            .write_all(line.as_bytes())
            .map_err(|_| "Gateway ticket bootstrap failed".to_owned())?;
        let _ = stream.flush();

        let mut buf = Vec::new();
        let mut reader = BufReader::new(stream.take((MAX_TICKET_RESPONSE_BYTES + 1) as u64));
        let n = reader
            .read_until(b'\n', &mut buf)
            .map_err(|_| "Gateway ticket bootstrap failed".to_owned())?;
        if n == 0 {
            return Err("Gateway ticket connection closed".to_owned());
        }
        if buf.len() > MAX_TICKET_RESPONSE_BYTES {
            return Err("Oversized gateway ticket response".to_owned());
        }
        let reply: Value = serde_json::from_slice(&buf)
            .map_err(|_| "Invalid gateway ticket response".to_owned())?;
        if reply.get("ok").and_then(Value::as_bool) != Some(true)
            || reply.get("protocol").and_then(Value::as_u64) != Some(u64::from(EXPECTED_PROTOCOL))
            || reply.get("id").and_then(Value::as_u64) != Some(1)
        {
            if reply.get("error").and_then(Value::as_str)
                == Some("PermissionError: bootstrap binding rejected")
            {
                return Err("The gateway does not serve this profile".to_owned());
            }
            return Err("Invalid gateway ticket response".to_owned());
        }
        let grant = reply
            .get("result")
            .ok_or_else(|| "Invalid gateway ticket response".to_owned())?;
        let ok_id =
            grant.get("instance_id").and_then(Value::as_str) == Some(endpoint.instance_id.as_str());
        let ok_home = grant.get("profile_id").and_then(Value::as_str) == Some(home.as_str());
        let ticket = grant
            .get("ticket")
            .and_then(Value::as_str)
            .filter(|t| is_safe_ticket(t))
            .ok_or_else(|| "Invalid gateway ticket response".to_owned())?;
        if !ok_id || !ok_home {
            return Err("Invalid gateway ticket response".to_owned());
        }
        Ok(ticket.to_owned())
    }
}

/// Mints a single-use ticket from the local gateway control socket.
pub fn mint_ticket(
    endpoint: &LocalGatewayEndpoint,
    purpose: TicketPurpose,
    routed_profile: Option<&str>,
) -> Result<String, String> {
    #[cfg(unix)]
    {
        unix_mint::mint(endpoint, purpose, routed_profile)
    }
    #[cfg(not(unix))]
    {
        bridge::mint(endpoint, purpose, routed_profile)
    }
}

/// `true` when `conn` is the registered local gateway, which signs with one-use tickets.
pub(crate) fn signs(conn: &Connection) -> bool {
    !conn.oauth && conn.token.is_empty() && is_registered_local(&conn.url)
}

/// Names the registered local gateway behind `conn` in place of a sign-in secret.
pub(crate) fn cache_identity(conn: &Connection) -> Option<String> {
    if conn.oauth || !conn.token.is_empty() {
        return None;
    }
    let ep = lookup_for_url(&conn.url)?;
    Some(format!("{}:{}", ep.instance_id, ep.authority_epoch))
}

fn query_profile(url: &Url) -> Option<String> {
    let mut pairs = url.query_pairs();
    pairs
        .find(|(k, _)| k == "profile")
        .map(|(_, v)| v.into_owned())
}

/// Returns a freshly minted native HTTP ticket for a request to `url` when `conn` is the
/// registered local gateway; returns `None` for any other gateway. The ticket names the
/// profile the request selects, or the gateway refuses it.
pub(crate) async fn native_ticket_for(
    conn: &Connection,
    method: &str,
    url: &Url,
    profile: Option<&str>,
) -> Option<Result<String, &'static str>> {
    if conn.oauth || !conn.token.is_empty() {
        return None;
    }
    let ep = lookup_for_url(&conn.url)?;
    let purpose = native_grant_purpose(url.path(), method);
    let prof = profile.map(str::to_owned).or_else(|| query_profile(url));
    let res = tokio::task::spawn_blocking(move || mint_ticket(&ep, purpose, prof.as_deref())).await;
    Some(match res {
        Ok(Ok(ticket)) => Ok(ticket),
        _ => Err(LOCAL_TICKET_FAILED),
    })
}

/// The ticket for a gateway or voice socket on the registered local gateway.
pub(crate) async fn ws_ticket_for(
    conn: &Connection,
    url: &Url,
) -> Option<Result<String, &'static str>> {
    let audio = url.path().starts_with("/api/audio/");
    if conn.oauth || !conn.token.is_empty() || !(audio || url.path() == "/api/ws") {
        return None;
    }
    let ep = lookup_for_url(&conn.url)?;
    let prof = query_profile(url).filter(|_| audio);
    let mint = move || mint_ticket(&ep, TicketPurpose::Interactive, prof.as_deref());
    Some(match tokio::task::spawn_blocking(mint).await {
        Ok(Ok(ticket)) => Ok(ticket),
        _ => Err(LOCAL_TICKET_FAILED),
    })
}

#[cfg(test)]
#[path = "local_gateway_tests.rs"]
mod tests;
#[cfg(all(test, unix))]
#[path = "local_gateway_wire_tests.rs"]
mod wire_tests;
