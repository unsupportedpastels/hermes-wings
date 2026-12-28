//! Single-use, short-lived WebSocket ticket store for `Sec-WebSocket-Protocol`
//! authentication between the embedded Portal and the loopback WS proxy.
//!
//! Tickets are 256-bit CSPRNG tokens encoded as unpadded base64url, default to
//! a 30-second TTL, are stored only as SHA-256 digests so raw tokens are never
//! retained after minting, are removed on first consumption, and are capped at
//! a bounded maximum entry count.

use std::collections::HashMap;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use rand::TryRngCore;
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::encode_base64_url_nopad;

/// Default lifetime of a minted WebSocket ticket (30 seconds).
pub const DEFAULT_TICKET_TTL: Duration = Duration::from_secs(30);

/// Default upper bound on concurrently stored unconsumed tickets.
pub const DEFAULT_MAX_TICKETS: usize = 256;

/// Entropy size of each WebSocket ticket in bytes (256 bits).
pub const TICKET_BYTE_LEN: usize = 32;

/// `Sec-WebSocket-Protocol` prefix carrying a gateway WebSocket ticket.
pub const GATEWAY_TICKET_PROTOCOL_PREFIX: &str = "hermes-gateway-ticket.";

/// `Sec-WebSocket-Protocol` prefix carrying a plugin WebSocket ticket.
pub const PLUGIN_TICKET_PROTOCOL_PREFIX: &str = "hermes-plugin-ticket.";

/// `Sec-WebSocket-Protocol` prefix carrying a device-worker WebSocket ticket. Workers dial
/// the gateway themselves, so no Portal socket accepts one.
pub const DEVICE_WORKER_TICKET_PROTOCOL_PREFIX: &str = "hermes-device-worker-ticket.";

/// Maximum byte length accepted for a `display_ticket` query parameter value.
pub const MAX_DISPLAY_TICKET_LEN: usize = 256;

/// Logical WebSocket channel requested by the embedded Portal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WsSocketKind {
    /// Bot Desktop RFB display stream (`/api/display/ws`, strictly ticket-only
    /// via `?display_ticket=` with no `Sec-WebSocket-Protocol`).
    Display,
    Gateway,
    HostTerminal,
    Plugin,
    /// Relayed remote-machine plugin socket (requires `plugin` scope).
    Relay,
    SpeakStream,
    TranscribeStream,
}

impl WsSocketKind {
    /// Canonical route suffix under `/__wings_ws/<socket>`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Display => "display",
            Self::Gateway => "gateway",
            Self::HostTerminal => "host-terminal",
            Self::Plugin => "plugin",
            Self::Relay => "relay",
            Self::SpeakStream => "speak-stream",
            Self::TranscribeStream => "transcribe-stream",
        }
    }

    /// Public `Sec-WebSocket-Protocol` value reflected after stripping the ticket.
    pub const fn public_protocol(self) -> &'static str {
        match self {
            Self::Plugin | Self::Relay => "hermes-plugin-v1",
            Self::Display
            | Self::Gateway
            | Self::HostTerminal
            | Self::SpeakStream
            | Self::TranscribeStream => "hermes-gateway-v1",
        }
    }

    /// Subprotocol prefix carrying the single-use ticket for this socket kind.
    pub const fn ticket_protocol_prefix(self) -> &'static str {
        match self {
            Self::Plugin | Self::Relay => PLUGIN_TICKET_PROTOCOL_PREFIX,
            Self::Display
            | Self::Gateway
            | Self::HostTerminal
            | Self::SpeakStream
            | Self::TranscribeStream => GATEWAY_TICKET_PROTOCOL_PREFIX,
        }
    }
}

/// Bound routing metadata associated with a single-use WebSocket ticket.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WsTicketTarget {
    pub socket: WsSocketKind,
    pub connection_id: String,
    pub profile: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// Freshly minted single-use WebSocket ticket.
#[derive(Clone, PartialEq, Eq)]
pub struct WsTicket {
    /// 43-character unpadded base64url encoding of 32 CSPRNG bytes.
    pub token: String,
    /// Monotonic expiration deadline.
    pub expires_at: Instant,
    /// Channel and scope bound to this ticket.
    pub target: WsTicketTarget,
}

impl WsTicket {
    /// Returns the `Sec-WebSocket-Protocol` token carrying this ticket.
    pub fn subprotocol(&self) -> String {
        format!(
            "{}{}",
            self.target.socket.ticket_protocol_prefix(),
            self.token
        )
    }

    /// Returns the full `Sec-WebSocket-Protocol` list (`[public, ticket]`).
    pub fn subprotocols(&self) -> Vec<String> {
        vec![
            self.target.socket.public_protocol().to_string(),
            self.subprotocol(),
        ]
    }
}

impl fmt::Debug for WsTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WsTicket")
            .field("token", &"[REDACTED]")
            .field("expires_at", &self.expires_at)
            .field("target", &self.target)
            .finish()
    }
}

/// Rejection reasons for [`WsTicketStore`] operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WsTicketError {
    /// Ticket header or token was absent or empty.
    Missing,
    /// Ticket existed but passed its expiration deadline.
    Expired,
    /// Ticket was unknown, already consumed (replayed), or bound to another socket.
    InvalidOrReplayed,
    /// Store reached its bounded maximum of active unconsumed tickets.
    CapacityExceeded,
    /// Operating-system CSPRNG failed to produce entropy.
    RngFailed,
}

impl fmt::Display for WsTicketError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => f.write_str("missing websocket ticket"),
            Self::Expired => f.write_str("websocket ticket expired"),
            Self::InvalidOrReplayed => f.write_str("invalid or already-used websocket ticket"),
            Self::CapacityExceeded => f.write_str("websocket ticket store capacity exceeded"),
            Self::RngFailed => f.write_str("failed to generate random websocket ticket"),
        }
    }
}

impl std::error::Error for WsTicketError {}

struct StoredTicket {
    expires_at: Instant,
    target: WsTicketTarget,
}

/// Thread-safe, bounded store for single-use WebSocket upgrade tickets.
pub struct WsTicketStore {
    ttl: Duration,
    max_entries: usize,
    entries: Mutex<HashMap<TicketDigest, StoredTicket>>,
}

impl Default for WsTicketStore {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for WsTicketStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WsTicketStore")
            .field("ttl", &self.ttl)
            .field("max_entries", &self.max_entries)
            .field("active_count", &self.len())
            .finish()
    }
}

impl WsTicketStore {
    /// Creates a store with [`DEFAULT_TICKET_TTL`] (30 s) and
    /// [`DEFAULT_MAX_TICKETS`] (256).
    pub fn new() -> Self {
        Self::with_limits(DEFAULT_TICKET_TTL, DEFAULT_MAX_TICKETS)
    }

    /// Creates a store with explicit TTL and bounded entry cap.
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

    /// Mints a new single-use 256-bit ticket bound to `target`.
    pub fn mint(&self, target: WsTicketTarget) -> Result<WsTicket, WsTicketError> {
        self.mint_at(target, Instant::now())
    }

    /// Deterministic variant of [`Self::mint`] accepting `now`.
    pub fn mint_at(&self, target: WsTicketTarget, now: Instant) -> Result<WsTicket, WsTicketError> {
        if self.max_entries == 0 {
            return Err(WsTicketError::CapacityExceeded);
        }

        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.retain(|_, entry| now < entry.expires_at);
        if guard.len() >= self.max_entries {
            return Err(WsTicketError::CapacityExceeded);
        }

        let mut raw = [0u8; TICKET_BYTE_LEN];
        OsRng
            .try_fill_bytes(&mut raw)
            .map_err(|_| WsTicketError::RngFailed)?;
        let token = encode_base64_url_nopad(&raw);
        let digest = ticket_digest(&token);
        let expires_at = now + self.ttl;

        guard.insert(
            digest,
            StoredTicket {
                expires_at,
                target: target.clone(),
            },
        );
        Ok(WsTicket {
            token,
            expires_at,
            target,
        })
    }

    /// Registers an externally minted single-use ticket by its SHA-256 digest.
    pub fn register(&self, token: &str, target: WsTicketTarget) -> Result<(), WsTicketError> {
        self.register_at(token, target, Instant::now())
    }

    /// Deterministic variant of [`Self::register`] accepting `now`.
    pub fn register_at(
        &self,
        token: &str,
        target: WsTicketTarget,
        now: Instant,
    ) -> Result<(), WsTicketError> {
        let trimmed = token.trim();
        if trimmed.is_empty() {
            return Err(WsTicketError::Missing);
        }
        if self.max_entries == 0 {
            return Err(WsTicketError::CapacityExceeded);
        }

        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.retain(|_, entry| now < entry.expires_at);
        let digest = ticket_digest(trimmed);
        if !guard.contains_key(&digest) && guard.len() >= self.max_entries {
            return Err(WsTicketError::CapacityExceeded);
        }
        guard.insert(
            digest,
            StoredTicket {
                expires_at: now + self.ttl,
                target,
            },
        );
        Ok(())
    }

    /// Consumes `token` at the current time, returning its bound target once.
    pub fn consume(&self, token: &str) -> Result<WsTicketTarget, WsTicketError> {
        self.consume_at(token, Instant::now())
    }

    /// Deterministic variant of [`Self::consume`] accepting `now`.
    pub fn consume_at(&self, token: &str, now: Instant) -> Result<WsTicketTarget, WsTicketError> {
        let trimmed = token.trim();
        if trimmed.is_empty() {
            return Err(WsTicketError::Missing);
        }

        let digest = ticket_digest(trimmed);
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(entry) = guard.remove(&digest) else {
            return Err(WsTicketError::InvalidOrReplayed);
        };
        if now >= entry.expires_at {
            return Err(WsTicketError::Expired);
        }
        Ok(entry.target)
    }

    /// Consumes `token` only if it matches `expected_socket` and is unexpired.
    ///
    /// A mismatched ticket is still removed so callers cannot probe socket kinds.
    pub fn consume_for(
        &self,
        token: &str,
        expected_socket: WsSocketKind,
        now: Instant,
    ) -> Result<WsTicketTarget, WsTicketError> {
        let target = self.consume_at(token, now)?;
        if target.socket != expected_socket {
            return Err(WsTicketError::InvalidOrReplayed);
        }
        Ok(target)
    }

    /// Removes all entries expired at or before `now`, returning how many were dropped.
    pub fn purge_expired(&self, now: Instant) -> usize {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let before = guard.len();
        guard.retain(|_, entry| now < entry.expires_at);
        before - guard.len()
    }

    /// Clears all outstanding tickets (for example on auth rotation or eviction).
    pub fn revoke_all(&self) {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.clear();
    }
}

/// Returns `true` when any protocol token starts with [`DEVICE_WORKER_TICKET_PROTOCOL_PREFIX`].
///
/// Used by `ws_proxy::validate_upgrade` to reject mixed Portal and device-worker subprotocol offers.
pub fn has_device_worker_protocol<I, S>(protocols: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    protocols.into_iter().any(|p| {
        p.as_ref()
            .trim()
            .starts_with(DEVICE_WORKER_TICKET_PROTOCOL_PREFIX)
    })
}

/// Extracts the single raw ticket token from a `Sec-WebSocket-Protocol` header
/// value for the given `socket` kind.
///
/// Returns `None` for [`WsSocketKind::Display`] (which carries its ticket in
/// `?display_ticket=`, parsed by [`extract_display_ticket_from_query`]), or when
/// the token is missing, empty, duplicated, or accompanied by a ticket carrying
/// the other socket family's prefix or a device-worker ticket.
pub fn extract_ticket_from_protocol_header(
    header_value: &str,
    socket: WsSocketKind,
) -> Option<&str> {
    if socket == WsSocketKind::Display || has_device_worker_protocol(header_value.split(',')) {
        return None;
    }
    let prefix = socket.ticket_protocol_prefix();
    let other_prefix = if prefix == GATEWAY_TICKET_PROTOCOL_PREFIX {
        PLUGIN_TICKET_PROTOCOL_PREFIX
    } else {
        GATEWAY_TICKET_PROTOCOL_PREFIX
    };
    let mut found: Option<&str> = None;
    for item in header_value.split(',').map(str::trim) {
        if item.starts_with(other_prefix) {
            return None;
        }
        if let Some(tok) = item.strip_prefix(prefix) {
            if !super::http::is_http_token(tok) || found.is_some() {
                return None;
            }
            found = Some(tok);
        }
    }
    found
}

/// Extracts the single non-empty `display_ticket` token from a raw query string.
///
/// Returns `None` unless `query` is strictly `display_ticket=<token>` where
/// `<token>` is 1..=[`MAX_DISPLAY_TICKET_LEN`] ASCII URL-safe base64 characters
/// (`[A-Za-z0-9_-]`), rejecting empty, duplicate, encoded, control-char, or
/// extra parameters.
pub fn extract_display_ticket_from_query(query: &str) -> Option<&str> {
    let token = query.strip_prefix("display_ticket=")?;
    (!token.is_empty()
        && token.len() <= MAX_DISPLAY_TICKET_LEN
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
    .then_some(token)
}

#[derive(Clone, Copy, Eq)]
pub(super) struct TicketDigest([u8; 32]);

impl PartialEq for TicketDigest {
    fn eq(&self, other: &Self) -> bool {
        ct_eq(&self.0, &other.0)
    }
}

impl Hash for TicketDigest {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}

pub(super) fn ct_eq(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}

pub(super) fn ticket_digest(token: &str) -> TicketDigest {
    let digest = Sha256::digest(token.as_bytes());
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    TicketDigest(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(socket: WsSocketKind) -> WsTicketTarget {
        WsTicketTarget {
            socket,
            connection_id: "local".into(),
            profile: "default".into(),
            plugin_id: None,
            path: None,
        }
    }

    #[test]
    fn register_stores_digest_single_use_and_respects_ttl_and_socket() {
        let store = WsTicketStore::with_limits(Duration::from_secs(30), 2);
        let t0 = Instant::now();
        assert_eq!(
            store.register_at("   ", target(WsSocketKind::Gateway), t0),
            Err(WsTicketError::Missing)
        );
        store
            .register_at("ext-tok-1", target(WsSocketKind::Gateway), t0)
            .unwrap();
        store
            .register_at("ext-tok-2", target(WsSocketKind::HostTerminal), t0)
            .unwrap();
        assert_eq!(
            store.register_at("ext-tok-3", target(WsSocketKind::Gateway), t0),
            Err(WsTicketError::CapacityExceeded)
        );
        assert!(
            store
                .consume_for(
                    "ext-tok-1",
                    WsSocketKind::Gateway,
                    t0 + Duration::from_secs(10)
                )
                .is_ok()
        );
        assert_eq!(
            store.consume_for(
                "ext-tok-1",
                WsSocketKind::Gateway,
                t0 + Duration::from_secs(10)
            ),
            Err(WsTicketError::InvalidOrReplayed)
        );
        assert_eq!(
            store.consume_for(
                "ext-tok-2",
                WsSocketKind::Gateway,
                t0 + Duration::from_secs(10)
            ),
            Err(WsTicketError::InvalidOrReplayed)
        );
        assert_eq!(
            store.consume_for(
                "ext-tok-2",
                WsSocketKind::HostTerminal,
                t0 + Duration::from_secs(10)
            ),
            Err(WsTicketError::InvalidOrReplayed)
        );
        store
            .register_at("ext-tok-exp", target(WsSocketKind::Plugin), t0)
            .unwrap();
        assert_eq!(
            store.consume_for(
                "ext-tok-exp",
                WsSocketKind::Plugin,
                t0 + Duration::from_secs(30)
            ),
            Err(WsTicketError::Expired)
        );
    }

    #[test]
    fn extract_ticket_rejects_duplicates_and_cross_socket_prefixes() {
        assert_eq!(
            extract_ticket_from_protocol_header(
                "hermes-gateway-v1, hermes-gateway-ticket.ok1",
                WsSocketKind::TranscribeStream
            ),
            Some("ok1")
        );
        for bad in [
            "",
            "hermes-gateway-v1",
            "hermes-gateway-ticket.",
            "hermes-gateway-ticket., hermes-gateway-ticket.a",
            "hermes-gateway-ticket.a, hermes-gateway-ticket.b",
            "hermes-gateway-ticket.a, hermes-plugin-ticket.b",
            "hermes-plugin-ticket.b",
            "hermes-device-worker-ticket.b",
            "hermes-gateway-ticket.a, hermes-device-worker-ticket.b",
            "hermes-gateway-ticket.abc\r\nX-Evil: 1",
            "hermes-gateway-ticket.abc def",
            "hermes-gateway-ticket.abc\0def",
            "hermes-gateway-ticket.abc;def",
        ] {
            assert_eq!(
                extract_ticket_from_protocol_header(bad, WsSocketKind::Gateway),
                None,
                "header={bad}"
            );
        }
        assert_eq!(
            extract_ticket_from_protocol_header(
                "hermes-plugin-ticket.p1, hermes-gateway-ticket.g1",
                WsSocketKind::Plugin
            ),
            None
        );
        assert!(has_device_worker_protocol(&[
            "hermes-gateway-v1".to_owned(),
            "hermes-gateway-ticket.ok".to_owned(),
            "hermes-device-worker-ticket.dw".to_owned(),
        ]));
        assert!(has_device_worker_protocol([
            " hermes-device-worker-ticket. "
        ]));
        assert!(!has_device_worker_protocol([
            "hermes-gateway-v1",
            "hermes-gateway-ticket.ok",
            "hermes-device-worker-v1",
        ]));
        let zero = WsTicketStore::with_limits(Duration::from_secs(5), 0);
        let t0 = Instant::now();
        assert_eq!(
            zero.mint_at(target(WsSocketKind::Gateway), t0).unwrap_err(),
            WsTicketError::CapacityExceeded
        );
        assert_eq!(
            zero.register_at("tok", target(WsSocketKind::Gateway), t0)
                .unwrap_err(),
            WsTicketError::CapacityExceeded
        );

        let store = WsTicketStore::with_limits(Duration::from_secs(5), 2);
        store
            .register_at("a", target(WsSocketKind::Gateway), t0)
            .unwrap();
        store
            .register_at("b", target(WsSocketKind::Gateway), t0)
            .unwrap();
        assert_eq!(store.purge_expired(t0 + Duration::from_secs(4)), 0);
        assert_eq!(store.purge_expired(t0 + Duration::from_secs(5)), 2);
        assert!(store.is_empty());
        store
            .register_at(
                "c",
                target(WsSocketKind::Gateway),
                t0 + Duration::from_secs(5),
            )
            .unwrap();
        store
            .register_at(
                "d",
                target(WsSocketKind::Gateway),
                t0 + Duration::from_secs(5),
            )
            .unwrap();
        store
            .register_at(
                "e",
                target(WsSocketKind::Gateway),
                t0 + Duration::from_secs(10),
            )
            .unwrap();
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn display_ticket_round_trip_serde_and_wrong_socket_rejection() {
        assert_eq!(WsSocketKind::Display.as_str(), "display");
        assert_eq!(WsSocketKind::Display.public_protocol(), "hermes-gateway-v1");
        assert_eq!(
            WsSocketKind::Display.ticket_protocol_prefix(),
            GATEWAY_TICKET_PROTOCOL_PREFIX
        );
        let wire = serde_json::to_string(&WsSocketKind::Display).unwrap();
        assert_eq!(wire, "\"display\"");
        assert_eq!(
            serde_json::from_str::<WsSocketKind>(&wire).unwrap(),
            WsSocketKind::Display
        );

        let store = WsTicketStore::with_limits(Duration::from_secs(30), 8);
        let t0 = Instant::now();
        let minted = store.mint_at(target(WsSocketKind::Display), t0).unwrap();
        assert!(!format!("{minted:?}").contains(&minted.token));
        assert_eq!(
            minted.subprotocols(),
            vec![
                "hermes-gateway-v1".to_owned(),
                format!("{GATEWAY_TICKET_PROTOCOL_PREFIX}{}", minted.token),
            ]
        );
        let hdr = minted.subprotocols().join(", ");
        assert_eq!(
            extract_ticket_from_protocol_header(&hdr, WsSocketKind::Display),
            None
        );
        assert_eq!(
            extract_ticket_from_protocol_header(
                &format!("hermes-plugin-ticket.{}", minted.token),
                WsSocketKind::Display
            ),
            None
        );
        let q = format!("display_ticket={}", minted.token);
        assert_eq!(
            extract_display_ticket_from_query(&q),
            Some(minted.token.as_str())
        );
        for bad_q in [
            "",
            "display_ticket=",
            "display_ticket=a\r\nb",
            "display_ticket=a\0b",
            "display_ticket=a&b=1",
            "foo=bar",
            "DISPLAY_TICKET=a",
            "display_ticket=a%20b",
            "display_ticket=a+b",
        ] {
            assert_eq!(
                extract_display_ticket_from_query(bad_q),
                None,
                "q={bad_q:?}"
            );
        }
        assert_eq!(MAX_DISPLAY_TICKET_LEN, 256);
        let max_tok = "a".repeat(MAX_DISPLAY_TICKET_LEN);
        assert_eq!(
            extract_display_ticket_from_query(&format!("display_ticket={max_tok}")),
            Some(max_tok.as_str())
        );
        assert_eq!(
            extract_display_ticket_from_query(&format!(
                "display_ticket={}",
                "a".repeat(MAX_DISPLAY_TICKET_LEN + 1)
            )),
            None
        );
        assert_eq!(
            store
                .consume_for(
                    &minted.token,
                    WsSocketKind::Display,
                    t0 + Duration::from_secs(29)
                )
                .unwrap()
                .socket,
            WsSocketKind::Display
        );
        assert_eq!(
            store.consume_for(&minted.token, WsSocketKind::Display, t0),
            Err(WsTicketError::InvalidOrReplayed)
        );

        for other in [
            WsSocketKind::Gateway,
            WsSocketKind::HostTerminal,
            WsSocketKind::Plugin,
            WsSocketKind::Relay,
            WsSocketKind::SpeakStream,
            WsSocketKind::TranscribeStream,
        ] {
            let d = store.mint_at(target(WsSocketKind::Display), t0).unwrap();
            assert_eq!(
                store.consume_for(&d.token, other, t0),
                Err(WsTicketError::InvalidOrReplayed),
                "other={other:?}"
            );
            assert_eq!(
                store.consume_for(&d.token, WsSocketKind::Display, t0),
                Err(WsTicketError::InvalidOrReplayed)
            );
        }
        let gw = store.mint_at(target(WsSocketKind::Gateway), t0).unwrap();
        assert_eq!(
            store.consume_for(&gw.token, WsSocketKind::Display, t0),
            Err(WsTicketError::InvalidOrReplayed)
        );
        let exp = store.mint_at(target(WsSocketKind::Display), t0).unwrap();
        assert_eq!(
            store.consume_for(
                &exp.token,
                WsSocketKind::Display,
                t0 + Duration::from_secs(30)
            ),
            Err(WsTicketError::Expired)
        );
    }

    #[test]
    fn ct_eq_checks_every_digest_byte() {
        let a = [0x5au8; 32];
        assert!(ct_eq(&a, &a));
        assert!(TicketDigest(a) == TicketDigest(a));
        for idx in 0..32 {
            let mut b = a;
            b[idx] ^= 0x01;
            assert!(!ct_eq(&a, &b), "byte={idx}");
            assert!(TicketDigest(a) != TicketDigest(b), "byte={idx}");
        }
    }
}
