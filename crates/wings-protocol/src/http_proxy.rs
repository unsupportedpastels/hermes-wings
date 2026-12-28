//! Authenticated `/api/*` HTTP proxy client and WebSocket ticket minter for
//! forwarding embedded Portal requests through a [`Connection`].

use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::time::Duration;

use reqwest::header::{CONTENT_TYPE, HeaderName, HeaderValue};
use url::{Host, Url};

use crate::api::Connection;
use crate::credentials::{RefreshError, ensure_fresh_bearer, runtime_headers};
use crate::gateway_auth;

#[path = "http_proxy_cache.rs"]
mod cache;
#[path = "http_proxy_headers.rs"]
mod headers;
mod observed;
#[path = "http_proxy_pool.rs"]
mod pool;
#[path = "http_proxy_retry.rs"]
mod retry;
#[path = "http_proxy_ticket.rs"]
mod ticket;

pub use cache::{
    ConditionalResponse, WINGS_USER_AGENT, clear_conditional_cache,
    clear_conditional_cache_for_origin, clear_for_connection_change, conditional_cache_stats,
    connection_identity_digest,
};
pub use headers::filter_request_extra_headers;
pub(crate) use headers::is_reserved_runtime_header;
#[cfg(test)]
pub(crate) use pool::loopback_build_count;
pub use pool::reset_idle_pools;
pub(crate) use pool::{cached_client, run_on_pool, run_sync, spawn_on_pool};
pub use retry::is_retryable_transport_message;
use ticket::{mint_scoped_ticket, mint_ticket, require_ticket};

pub(crate) fn is_graphic_token(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_graphic())
}

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// A live call's token can take the gateway 40 s, which is what Desktop waits for too.
const VOICE_TOKEN_TIMEOUT: Duration = Duration::from_secs(45);
const WS_TICKET_PATH: &str = "/api/auth/ws-ticket";
const WEBAPP_SOCKET_TICKET_PATH: &str = "/api/webapp/socket-ticket";
const HEADER_PROFILE: HeaderName = HeaderName::from_static("x-hermes-profile");
const HEADER_CONNECTION_ID: HeaderName = HeaderName::from_static("x-hermes-connection-id");
const BAD_PATH: &[&str] = &["..", "\\", "\0", "@", "://", "\r", "\n", "?", "#"];
const BAD_ENCODED: &[&str] = &["%2e%2e", ".%2e", "%2e.", "%5c", "%00", "%40", "%0d", "%0a"];

/// Maximum request or default response body size accepted by [`HttpProxyClient`] (4 MiB).
pub const MAX_PROXY_BODY_BYTES: usize = 4 * 1024 * 1024;
/// Maximum request body size accepted by [`HttpProxyClient`] for `/api/ops/transfer/*` (8 MiB).
pub const MAX_TRANSFER_PROXY_BODY_BYTES: usize = 8 * 1024 * 1024;
/// Largest file the gateway stages through [`FILE_UPLOAD_PATH`] (16 MiB).
pub const MAX_UPLOAD_FILE_BYTES: usize = 16 * 1024 * 1024;
/// Route that stages one file on the gateway's machine.
pub const FILE_UPLOAD_PATH: &str = "/api/chat/file-upload";
pub const IMAGE_UPLOAD_PATH: &str = "/api/chat/image-upload";
pub const MEDIA_UPLOAD_PATH: &str = "/api/chat/media-upload";
/// Routes that carry a file's whole text (8 MiB at most) to the gateway.
const TEXT_BODY_PATHS: [&str; 2] = ["/api/fs/write-text", EXPORT_PATH];
/// Largest text the gateway saves.
pub const MAX_TEXT_SAVE_BYTES: usize = 8 * 1024 * 1024;
/// Route that reads a text file for its preview.
pub const READ_TEXT_PATH: &str = "/api/fs/read-text";
/// Largest answer to [`READ_TEXT_PATH`]: a 64 MiB file, and room for the characters JSON spells out.
pub const MAX_TEXT_BODY_BYTES: usize = 160 * 1024 * 1024;
/// Room for the multipart framing around an uploaded file.
const UPLOAD_FRAMING_BYTES: usize = 64 * 1024;
/// A whole file can take longer than other requests on a slow line.
const FILE_TIMEOUT: Duration = Duration::from_secs(180);
/// The gateway plans and writes a report in up to five minutes each.
const EXPORT_PATH: &str = "/api/fs/export-report";
const EXPORT_TIMEOUT: Duration = Duration::from_secs(660);
/// Maximum response body size permitted by [`HttpProxyClient::forward_async_with_limit`] (25 MiB).
pub const MAX_DOWNLOAD_BODY_BYTES: usize = 25 * 1024 * 1024;

/// Returns the request-body byte cap for `path`: 8 MiB on `/api/ops/transfer/*`, a 16 MiB file on
/// [`FILE_UPLOAD_PATH`], an 8 MiB text where one is saved or exported, and [`MAX_PROXY_BODY_BYTES`] (4 MiB) on all other routes.
pub fn max_request_body_bytes(path: &str) -> usize {
    match path {
        FILE_UPLOAD_PATH => MAX_UPLOAD_FILE_BYTES + UPLOAD_FRAMING_BYTES,
        IMAGE_UPLOAD_PATH => 4 * (25 * 1024 * 1024_usize).div_ceil(3) + UPLOAD_FRAMING_BYTES,
        MEDIA_UPLOAD_PATH => 4 * (64 * 1024 * 1024_usize).div_ceil(3) + UPLOAD_FRAMING_BYTES,
        p if TEXT_BODY_PATHS.contains(&p) => 2 * MAX_TEXT_SAVE_BYTES + UPLOAD_FRAMING_BYTES,
        p if is_transfer_api_path(p) => MAX_TRANSFER_PROXY_BODY_BYTES,
        _ => MAX_PROXY_BODY_BYTES,
    }
}

fn is_transfer_api_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/api/ops/transfer/") else {
        return false;
    };
    if rest.is_empty() || validate_api_path(path).is_err() {
        return false;
    }
    let lower = rest.to_ascii_lowercase();
    if lower.contains("%2e") || lower.contains("%2f") {
        return false;
    }
    rest.split('/')
        .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

/// Scope parameters for `POST /api/webapp/socket-ticket` matching `519585b`
/// (`hermes_cli/web_routers/webapp.py:332`).
///
/// Single-ticket requests send an empty body and encode `socket`, optional
/// `profile`, optional `plugin` (required for `"plugin"`, optional for
/// `"relay"`), and optional `connection_id` (required when `socket` is
/// `"relay"` with `plugin`, forbidden otherwise) as query parameters. The
/// upstream route does not accept a `path` parameter or a single-ticket JSON
/// object body.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScopedWsTicketRequest {
    pub socket: String,
    pub profile: Option<String>,
    pub plugin: Option<String>,
    pub connection_id: Option<String>,
}

/// Outcome of minting a scoped upstream WebSocket ticket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScopedWsTicket {
    /// Upstream minted a single-use ticket.
    Issued(String),
    /// Gateway rejected ticket minting with a fallback-eligible status (`401`/`403`/`404`/`405`).
    Unavailable(u16),
}

/// Outbound HTTP API request forwarded through [`HttpProxyClient`].
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ProxyRequest {
    pub method: String,
    pub path: String,
    pub query: Option<String>,
    pub content_type: Option<String>,
    pub profile: Option<String>,
    pub connection_id: Option<String>,
    pub extra_headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl fmt::Debug for ProxyRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxyRequest")
            .field("method", &self.method)
            .field("path", &self.path)
            .field("has_query", &self.query.is_some())
            .field("content_type", &self.content_type)
            .field("profile", &self.profile)
            .field("connection_id", &self.connection_id)
            .field("extra_header_count", &self.extra_headers.len())
            .field("body_len", &self.body.len())
            .finish()
    }
}

/// HTTP API response returned by [`HttpProxyClient`].
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ProxyResponse {
    pub status: u16,
    pub content_type: String,
    pub extra_headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl fmt::Debug for ProxyResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxyResponse")
            .field("status", &self.status)
            .field("content_type", &self.content_type)
            .field("extra_header_count", &self.extra_headers.len())
            .field("body_len", &self.body.len())
            .finish()
    }
}

/// Redacted error returned by [`HttpProxyClient`] (never includes tokens or raw URLs).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProxyError {
    InvalidUrl(&'static str),
    InvalidPath(&'static str),
    InvalidMethod(&'static str),
    InvalidRequest(&'static str),
    RedirectBlocked(u16),
    HttpStatus(u16),
    InvalidResponse(&'static str),
    Transport(&'static str),
}

impl fmt::Display for ProxyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUrl(m)
            | Self::InvalidPath(m)
            | Self::InvalidMethod(m)
            | Self::InvalidRequest(m)
            | Self::InvalidResponse(m)
            | Self::Transport(m) => f.write_str(m),
            Self::RedirectBlocked(c) => write!(f, "unexpected redirect status {c}"),
            Self::HttpStatus(c) => write!(f, "upstream gateway returned status {c}"),
        }
    }
}

impl std::error::Error for ProxyError {}

/// Authenticated HTTP proxy client bound to a gateway [`Connection`].
///
/// Requests reuse a lazily initialized, process-wide `reqwest::Client` pair
/// (loopback and HTTPS kept separate, with no cookie jar or default auth
/// headers) and run on the shared `"wings-http-proxy"` Tokio runtime so pooled
/// connections stay independent of caller runtime lifetimes.
#[derive(Clone)]
pub struct HttpProxyClient {
    connection: Connection,
}

impl fmt::Debug for HttpProxyClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpProxyClient")
            .field("oauth", &self.connection.oauth)
            .field("has_token", &!self.connection.token.is_empty())
            .field("profile", &self.connection.profile)
            .finish()
    }
}

impl HttpProxyClient {
    /// Builds a new proxy client bound to `connection`.
    pub fn new(connection: Connection) -> Result<Self, ProxyError> {
        Ok(Self { connection })
    }

    /// Returns the gateway [`Connection`] configured for this proxy client.
    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    /// Synchronously forwards `request` through the shared Tokio runtime.
    pub fn forward(&self, request: &ProxyRequest) -> Result<ProxyResponse, ProxyError> {
        Ok(self.forward_conditional(request)?.response)
    }

    /// Synchronously forwards `request`, reporting whether a `304 Not Modified`
    /// response was satisfied from the bounded conditional-GET cache.
    pub fn forward_conditional(
        &self,
        request: &ProxyRequest,
    ) -> Result<ConditionalResponse, ProxyError> {
        let (conn, req) = (self.connection.clone(), request.clone());
        pool::run_sync(async move {
            send_request_inner(None, &conn, &req, MAX_PROXY_BODY_BYTES, false, None).await
        })
    }

    /// Synchronously forwards `request` bypassing Wings' conditional-GET cache
    /// so proxied webview callers keep their own validators and see real `304`s.
    pub fn forward_passthrough(&self, request: &ProxyRequest) -> Result<ProxyResponse, ProxyError> {
        let (conn, mut req) = (self.connection.clone(), request.clone());
        let out = pool::run_sync(async move {
            let out = send_request_inner(None, &conn, &req, MAX_PROXY_BODY_BYTES, true, None).await;
            crate::secret::wipe_body(&req.path, &mut req.body);
            out
        })?;
        Ok(out.response)
    }

    /// Asynchronously forwards `request` to the configured gateway `/api/*` endpoint.
    pub async fn forward_async(&self, request: &ProxyRequest) -> Result<ProxyResponse, ProxyError> {
        self.forward_async_with_limit(request, MAX_PROXY_BODY_BYTES)
            .await
    }

    /// Asynchronously forwards `request` with a per-request response body cap in
    /// `1..=MAX_DOWNLOAD_BODY_BYTES` (rejects `0`; clamps larger values).
    pub async fn forward_async_with_limit(
        &self,
        request: &ProxyRequest,
        max_response_bytes: usize,
    ) -> Result<ProxyResponse, ProxyError> {
        let cap = normalize_response_limit(&request.path, max_response_bytes)?;
        let (conn, req) = (self.connection.clone(), request.clone());
        pool::run_on_pool(async move { send_request_cached(&conn, &req, cap).await }).await?
    }

    /// Like [`Self::forward_async_with_limit`], also naming the stored reply behind the answer.
    pub async fn forward_conditional_async(
        &self,
        request: &ProxyRequest,
        max_response_bytes: usize,
    ) -> Result<ConditionalResponse, ProxyError> {
        let cap = normalize_response_limit(&request.path, max_response_bytes)?;
        let (conn, req) = (self.connection.clone(), request.clone());
        let send = async move { send_request_inner(None, &conn, &req, cap, false, None).await };
        pool::run_on_pool(send).await?
    }

    /// Synchronously mints a WebSocket ticket via `POST /api/auth/ws-ticket`.
    pub fn mint_ws_ticket(&self) -> Result<String, ProxyError> {
        let conn = self.connection.clone();
        pool::run_sync(async move { mint_ticket(&conn).await })
    }

    /// Asynchronously mints a WebSocket ticket via `POST /api/auth/ws-ticket`,
    /// matching [`crate::transport`] ticket validation.
    pub async fn mint_ws_ticket_async(&self) -> Result<String, ProxyError> {
        let conn = self.connection.clone();
        pool::run_on_pool(async move { mint_ticket(&conn).await }).await?
    }

    /// Synchronously mints a single-use, socket-scoped WebSocket ticket via
    /// `POST /api/webapp/socket-ticket`, falling back to `POST /api/auth/ws-ticket`
    /// only for `"gateway"` when the target surface does not serve webapp socket
    /// tickets (`405` or non-profile `404`).
    pub fn mint_scoped_ws_ticket(&self, req: &ScopedWsTicketRequest) -> Result<String, ProxyError> {
        self.mint_scoped_ws_ticket_outcome(req)
            .and_then(require_ticket)
    }

    /// Like [`Self::mint_scoped_ws_ticket`], returning [`ScopedWsTicket::Unavailable`] for
    /// fallback-eligible gateway statuses (`401`/`403`/`404`/`405`, excluding missing-profile `404`).
    pub fn mint_scoped_ws_ticket_outcome(
        &self,
        request: &ScopedWsTicketRequest,
    ) -> Result<ScopedWsTicket, ProxyError> {
        let (conn, req) = (self.connection.clone(), request.clone());
        pool::run_sync(async move { mint_scoped_ticket(&conn, &req).await })
    }

    /// Asynchronously mints a single-use, socket-scoped WebSocket ticket via
    /// `POST /api/webapp/socket-ticket` with the same `"gateway"` fallback as
    /// [`Self::mint_scoped_ws_ticket`].
    pub async fn mint_scoped_ws_ticket_async(
        &self,
        request: &ScopedWsTicketRequest,
    ) -> Result<String, ProxyError> {
        let (conn, req) = (self.connection.clone(), request.clone());
        pool::run_on_pool(async move { mint_scoped_ticket(&conn, &req).await })
            .await?
            .and_then(require_ticket)
    }

    #[cfg(test)]
    fn sync_engine(&self) -> Result<&'static pool::SyncEngine, ProxyError> {
        pool::sync_engine()
    }
}

/// Validates that `path` is strictly confined under `/api/` with no traversal or
/// URL-smuggling sequences.
pub fn validate_api_path(path: &str) -> Result<(), ProxyError> {
    if !path.starts_with("/api/") {
        return Err(ProxyError::InvalidPath("API path must start with /api/"));
    }
    if path.chars().any(char::is_control) || BAD_PATH.iter().any(|tok| path.contains(tok)) {
        return Err(ProxyError::InvalidPath("API path contains forbidden text"));
    }
    let lower = path.to_ascii_lowercase();
    if BAD_ENCODED.iter().any(|tok| lower.contains(tok)) {
        return Err(ProxyError::InvalidPath("API path contains encoded escape"));
    }
    Ok(())
}

fn parse_method(raw: &str) -> Result<reqwest::Method, ProxyError> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "GET" => Ok(reqwest::Method::GET),
        "POST" => Ok(reqwest::Method::POST),
        "PUT" => Ok(reqwest::Method::PUT),
        "PATCH" => Ok(reqwest::Method::PATCH),
        "DELETE" => Ok(reqwest::Method::DELETE),
        _ => Err(ProxyError::InvalidMethod("HTTP method is not allowed")),
    }
}

const LOCALHOST_LOOPBACK_ADDRS: [SocketAddr; 2] = [
    SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)),
    SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::LOCALHOST, 0, 0, 0)),
];

/// Pins `localhost` DNS lookups to IPv4/IPv6 loopback (`127.0.0.1`, `[::1]`),
/// matching the WebSocket dialers. Port `0` preserves the URL's explicit or
/// scheme-default port. Also sets the proxy rules shared with live connections, which a later
/// `no_proxy()` removes.
pub(crate) fn pin_localhost_loopback(builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    builder
        .proxy(crate::net_proxy::for_requests())
        .resolve_to_addrs("localhost", &LOCALHOST_LOOPBACK_ADDRS)
}

/// Blocking counterpart to [`pin_localhost_loopback`].
pub(crate) fn pin_localhost_loopback_blocking(
    builder: reqwest::blocking::ClientBuilder,
) -> reqwest::blocking::ClientBuilder {
    builder
        .proxy(crate::net_proxy::for_requests())
        .resolve_to_addrs("localhost", &LOCALHOST_LOOPBACK_ADDRS)
}

pub(crate) fn is_loopback_url(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        Some(Host::Domain("localhost")) => true,
        _ => false,
    }
}

pub(crate) fn validate_gateway_base(conn: &Connection) -> Result<(Url, bool), ProxyError> {
    let raw = conn.url.trim();
    if raw.contains('\\') || raw.chars().any(char::is_control) {
        return Err(ProxyError::InvalidUrl("invalid gateway URL"));
    }
    let mut url = Url::parse(raw).map_err(|_| ProxyError::InvalidUrl("invalid gateway URL"))?;
    let has_extra = !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url.query().is_some()
        || url.host().is_none();
    if has_extra {
        return Err(ProxyError::InvalidUrl("invalid gateway URL components"));
    }
    let loopback = is_loopback_url(&url);
    let scheme = match url.scheme() {
        "http" | "ws" if loopback => "http",
        "http" | "ws" => return Err(ProxyError::InvalidUrl("HTTP allowed only on loopback")),
        "https" | "wss" => "https",
        _ => return Err(ProxyError::InvalidUrl("invalid gateway URL scheme")),
    };
    let _ = url.set_scheme(scheme);
    let trimmed = url.path().trim_end_matches('/');
    let prefix = trimmed
        .strip_suffix("/api/ws")
        .unwrap_or(trimmed)
        .to_owned();
    url.set_path(&prefix);
    Ok((url, scheme == "http"))
}

#[derive(Default)]
struct ResolvedAuth {
    bearer: Option<String>,
    header: Option<(&'static str, HeaderValue)>,
}

fn max_response_bytes(path: &str) -> usize {
    if path == READ_TEXT_PATH {
        MAX_TEXT_BODY_BYTES
    } else {
        MAX_DOWNLOAD_BODY_BYTES
    }
}

fn normalize_response_limit(path: &str, max_bytes: usize) -> Result<usize, ProxyError> {
    if max_bytes == 0 {
        return Err(ProxyError::InvalidRequest(
            "response limit must be positive",
        ));
    }
    Ok(max_bytes.clamp(1, max_response_bytes(path)))
}

fn make_auth_header(
    name: &'static str,
    raw: &str,
) -> Result<(&'static str, HeaderValue), ProxyError> {
    let mut val = HeaderValue::from_str(raw)
        .map_err(|_| ProxyError::InvalidRequest("invalid authorization token"))?;
    val.set_sensitive(true);
    Ok((name, val))
}

async fn resolve_auth(conn: &Connection) -> Result<ResolvedAuth, ProxyError> {
    if conn.token.is_empty() {
        return Ok(ResolvedAuth::default());
    }
    if !is_graphic_token(&conn.token) {
        return Err(ProxyError::InvalidRequest("invalid authorization token"));
    }
    let (bearer, name, raw) = if conn.oauth {
        let token = match ensure_fresh_bearer(&conn.url, &conn.token, false).await {
            Ok(Some(fresh)) => fresh,
            Ok(None) | Err(RefreshError::Transport(_)) => conn.token.clone(),
            Err(RefreshError::AuthRejected) => return Err(ProxyError::HttpStatus(401)),
        };
        if !is_graphic_token(&token) {
            return Err(ProxyError::InvalidRequest("invalid authorization token"));
        }
        let hdr = format!("Bearer {token}");
        (Some(token), "authorization", hdr)
    } else {
        (None, "x-hermes-session-token", conn.token.clone())
    };
    let header = Some(make_auth_header(name, &raw)?);
    Ok(ResolvedAuth { bearer, header })
}

pub(crate) async fn auth_header(
    conn: &Connection,
) -> Result<Option<(&'static str, HeaderValue)>, ProxyError> {
    Ok(resolve_auth(conn).await?.header)
}

/// The signature a gateway without a stored secret wants on this request; `None` for others.
async fn signed_header(
    conn: &Connection,
    method: &reqwest::Method,
    target: &Url,
    profile: Option<&str>,
) -> Result<Option<(&'static str, HeaderValue)>, ProxyError> {
    let signed = gateway_auth::http_auth(conn, method.as_str(), target, profile).await;
    let signed = signed.transpose().map_err(ProxyError::Transport)?;
    signed
        .map(|(name, value)| make_auth_header(name, &value))
        .transpose()
}

async fn send_request_cached(
    conn: &Connection,
    request: &ProxyRequest,
    max_bytes: usize,
) -> Result<ProxyResponse, ProxyError> {
    send_request_inner(None, conn, request, max_bytes, false, None)
        .await
        .map(|out| out.response)
}

#[cfg(test)]
async fn send_request(
    https: &reqwest::Client,
    loopback: &reqwest::Client,
    conn: &Connection,
    request: &ProxyRequest,
    max_bytes: usize,
) -> Result<ProxyResponse, ProxyError> {
    let clients = Some((https, loopback));
    send_request_inner(clients, conn, request, max_bytes, false, None)
        .await
        .map(|out| out.response)
}

async fn send_request_inner(
    clients: Option<(&reqwest::Client, &reqwest::Client)>,
    conn: &Connection,
    request: &ProxyRequest,
    max_bytes: usize,
    bypass_cache: bool,
    mut overrun: Option<&mut observed::Overrun>,
) -> Result<ConditionalResponse, ProxyError> {
    let moved = crate::remote_owner::reroute(request)?;
    let (conn, request) = moved.as_ref().map_or((conn, request), |(c, r)| (c, r));
    let method = parse_method(&request.method)?;
    validate_api_path(&request.path)?;
    let profile_header =
        headers::validate_scope_header(request.profile.as_deref(), "invalid profile header")?;
    let connection_id_header = headers::validate_scope_header(
        request.connection_id.as_deref(),
        "invalid connection-id header",
    )?;
    let req_extra = headers::prepare_request_headers(&request.extra_headers)?;
    let query = request.query.as_deref().filter(|q| !q.is_empty());
    if query.is_some_and(|q| q.chars().any(|c| c.is_control() || matches!(c, '#' | '\\'))) {
        return Err(ProxyError::InvalidRequest("query contains forbidden byte"));
    }
    if request.body.len() > max_request_body_bytes(&request.path) {
        return Err(ProxyError::InvalidRequest("request body too large"));
    }
    let (base, is_http) = validate_gateway_base(conn)?;
    let mut target = base.clone();
    let prefix = base.path().trim_end_matches('/');
    target.set_path(&format!("{prefix}{}", request.path));
    target.set_query(query);
    let same_origin = target.scheme() == base.scheme()
        && target.host() == base.host()
        && target.port_or_known_default() == base.port_or_known_default()
        && target.username().is_empty()
        && target.password().is_none();
    if !same_origin {
        return Err(ProxyError::InvalidPath("target escaped gateway origin"));
    }
    let needs_content_length = matches!(
        method,
        reqwest::Method::POST | reqwest::Method::PUT | reqwest::Method::PATCH
    );
    let content_type_header = match request.content_type.as_deref() {
        Some(raw) if raw.chars().any(char::is_control) => {
            return Err(ProxyError::InvalidRequest("invalid content-type"));
        }
        Some(raw) if !raw.trim().is_empty() => Some(
            HeaderValue::from_str(raw.trim())
                .map_err(|_| ProxyError::InvalidRequest("invalid content-type"))?,
        ),
        _ => None,
    };
    let extra = runtime_headers(&conn.url);
    let auth = resolve_auth(conn).await?;
    let signed = || signed_header(conn, &method, &target, request.profile.as_deref());
    let raw_transfer = cache::is_raw_transfer_request(&request.path, &req_extra, max_bytes);
    let pooled;
    let client = if let Some((https, loopback)) = clients {
        if is_http { loopback } else { https }
    } else {
        pooled = if raw_transfer {
            pool::cached_client_raw(is_http)?
        } else {
            pool::cached_client(is_http)?
        };
        &*pooled
    };
    let build_request = |hdr: Option<&(&'static str, HeaderValue)>, inm: Option<&str>| {
        let mut builder = client.request(method.clone(), target.clone());
        if request.path == crate::voice_live::session::SESSION_PATH {
            builder = builder.timeout(VOICE_TOKEN_TIMEOUT);
        }
        for (k, v) in &extra {
            if is_reserved_runtime_header(k)
                || (content_type_header.is_some() && k.eq_ignore_ascii_case("content-type"))
            {
                continue;
            }
            if let (Ok(n), Ok(mut val)) = (
                HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(v),
            ) {
                val.set_sensitive(true);
                builder = builder.header(n, val);
            }
        }
        if let Some((name, val)) = hdr {
            builder = builder.header(*name, val.clone());
        }
        for (name, opt) in [
            (CONTENT_TYPE, &content_type_header),
            (HEADER_PROFILE, &profile_header),
            (HEADER_CONNECTION_ID, &connection_id_header),
        ] {
            if let Some(val) = opt.clone() {
                builder = builder.header(name, val);
            }
        }
        builder = headers::apply_request_headers(builder, &req_extra);
        if let Some(etag) = inm
            && let Ok(val) = HeaderValue::from_str(etag)
        {
            builder = builder.header(reqwest::header::IF_NONE_MATCH, val);
        }
        if request.path == EXPORT_PATH {
            builder = builder.timeout(EXPORT_TIMEOUT);
        } else if matches!(
            request.path.as_str(),
            FILE_UPLOAD_PATH | IMAGE_UPLOAD_PATH | MEDIA_UPLOAD_PATH
        ) {
            let secs = ((request.body.len() / 65_536) as u64 + 60).min(1200);
            builder = builder.timeout(FILE_TIMEOUT.max(Duration::from_secs(secs)));
        } else if TEXT_BODY_PATHS.contains(&request.path.as_str())
            || max_bytes > MAX_DOWNLOAD_BODY_BYTES
        {
            builder = builder.timeout(FILE_TIMEOUT);
        }
        if !request.body.is_empty() {
            builder = builder.body(request.body.clone());
        } else if needs_content_length {
            builder = builder.header(reqwest::header::CONTENT_LENGTH, 0);
        }
        builder
    };
    let use_cache =
        cache::is_eligible_request(&method, &request.path, &req_extra, max_bytes, bypass_cache);
    let gateway_id = gateway_auth::cache_identity(conn)
        .and_then(|id| make_auth_header(gateway_auth::TICKET_HEADER, &id).ok());
    let start_lookup = |hdr: Option<&(&'static str, HeaderValue)>| {
        let hdr = gateway_id.as_ref().or(hdr);
        use_cache.then(|| {
            cache::CacheLookup::start(
                &target,
                hdr.map(|(n, v)| (*n, v)),
                &extra,
                profile_header.as_ref(),
                connection_id_header.as_ref(),
                &req_extra,
            )
        })
    };
    let mut active_auth = signed().await?.or(auth.header);
    let mut lookup = start_lookup(active_auth.as_ref());
    let mut retries = 0usize;
    loop {
        let inm = lookup.as_ref().and_then(cache::CacheLookup::etag);
        let mut resp = match build_request(active_auth.as_ref(), inm).send().await {
            Ok(resp) => resp,
            Err(e) => {
                retry::wait_retry(&method, &mut retries, e, false).await?;
                active_auth = signed().await?.or(active_auth);
                continue;
            }
        };
        if resp.status().as_u16() == 401
            && let Some(current) = auth.bearer.as_deref()
            && active_auth
                .as_ref()
                .and_then(|(_, v)| v.to_str().ok())
                .and_then(|s| s.strip_prefix("Bearer "))
                == Some(current)
            && let Ok(Some(rotated)) = ensure_fresh_bearer(&conn.url, current, true).await
            && is_graphic_token(&rotated)
            && rotated != current
        {
            active_auth = Some(make_auth_header(
                "authorization",
                &format!("Bearer {rotated}"),
            )?);
            lookup = start_lookup(active_auth.as_ref());
            let inm2 = lookup.as_ref().and_then(cache::CacheLookup::etag);
            resp = match build_request(active_auth.as_ref(), inm2).send().await {
                Ok(resp) => resp,
                Err(e) => {
                    retry::wait_retry(&method, &mut retries, e, false).await?;
                    continue;
                }
            };
        }
        let (status, code) = (resp.status(), resp.status().as_u16());
        if status.is_redirection() && status != reqwest::StatusCode::NOT_MODIFIED {
            return Err(ProxyError::RedirectBlocked(code));
        }
        let content_type = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|v| !v.is_empty() && !v.bytes().any(|b| matches!(b, 0 | b'\r' | b'\n')))
            .unwrap_or("application/json; charset=utf-8")
            .to_string();
        let extra_headers = headers::collect_response_headers(resp.headers());
        if code == 304
            && let Some(lk) = lookup.as_mut()
        {
            match lk.on_not_modified(resp.headers(), &extra_headers) {
                cache::NotModifiedAction::Hit(stored) => return Ok(stored),
                cache::NotModifiedAction::Refetch if lk.retry_without_validator() => {
                    active_auth = signed().await?.or(active_auth);
                    continue;
                }
                cache::NotModifiedAction::Refetch | cache::NotModifiedAction::Raw => {}
            }
        }
        let raw_headers = lookup.is_some().then(|| resp.headers().clone());
        let body = if matches!(code, 204 | 304) {
            Vec::new()
        } else {
            match retry::read_body_bounded(&mut resp, code, max_bytes, overrun.as_deref_mut()).await
            {
                Ok(bytes) => bytes,
                Err(retry::BodyErr::TooBig) => {
                    return Err(ProxyError::InvalidResponse("response body too large"));
                }
                Err(retry::BodyErr::Wire(e)) => {
                    retry::wait_retry(&method, &mut retries, e, true).await?;
                    active_auth = signed().await?.or(active_auth);
                    continue;
                }
            }
        };
        let response = ProxyResponse {
            status: code,
            content_type,
            extra_headers,
            body,
        };
        if let (Some(lk), Some(hdrs)) = (lookup.as_ref(), raw_headers.as_ref()) {
            return Ok(lk.on_response(hdrs, response));
        }
        return Ok(ConditionalResponse {
            response,
            not_modified: false,
            reply: None,
        });
    }
}

#[cfg(test)]
mod audit_tests;
#[cfg(test)]
mod retry_tests;
#[cfg(test)]
#[path = "http_proxy_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "http_proxy/relay_local_tests.rs"]
mod relay_local_tests;
