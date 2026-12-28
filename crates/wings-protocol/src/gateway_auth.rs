//! Signs requests to gateways that Wings reaches without a stored secret: the local gateway of
//! this computer and machines opened over SSH.
//!
//! Every HTTP request and socket asks here, so a new kind of gateway needs one new line below
//! and no request path can know about one kind and forget the other.

use crate::api::Connection;
use crate::{local_gateway, ssh_remote};
use url::Url;

/// Header that carries a one-use HTTP ticket.
pub(crate) const TICKET_HEADER: &str = "x-hermes-gateway-ticket";

/// What signs a socket.
pub(crate) enum WsAuth {
    Ticket(String),
    Token(String),
}

impl WsAuth {
    /// Puts the token in the query, or returns the ticket's subprotocols.
    pub(crate) fn apply(self, url: &mut Url) -> Vec<String> {
        match self {
            Self::Token(token) => {
                url.query_pairs_mut().append_pair("token", &token);
                Vec::new()
            }
            Self::Ticket(ticket) => vec![
                "hermes-gateway-v1".into(),
                format!("hermes-gateway-ticket.{ticket}"),
            ],
        }
    }
}

/// `true` when requests on `conn` can be signed: with a stored secret, or by the gateway itself.
pub(crate) fn has_auth(conn: &Connection) -> bool {
    !conn.token.is_empty() || local_gateway::signs(conn) || ssh_remote::signs(conn)
}

/// The header that signs one request; `None` when `conn` signs in with its own secret.
pub(crate) async fn http_auth(
    conn: &Connection,
    method: &str,
    url: &Url,
    profile: Option<&str>,
) -> Option<Result<(&'static str, String), &'static str>> {
    if let Some(ticket) = local_gateway::native_ticket_for(conn, method, url, profile).await {
        return Some(ticket.map(|ticket| (TICKET_HEADER, ticket)));
    }
    ssh_remote::http_auth(conn, method, url, profile).await
}

/// Signs a gateway or voice socket; `None` for other sockets and gateways.
pub(crate) async fn ws_auth(conn: &Connection, url: &Url) -> Option<Result<WsAuth, &'static str>> {
    if let Some(ticket) = local_gateway::ws_ticket_for(conn, url).await {
        return Some(ticket.map(WsAuth::Ticket));
    }
    ssh_remote::ws_auth(conn, url).await
}

/// Names the gateway behind `conn` in place of a secret. Each request carries a new ticket, so
/// cached answers are filed under this name; otherwise every repeated read would be a download.
/// A sign-in counts by its user, because its token is renewed all the time.
pub(crate) fn cache_identity(conn: &Connection) -> Option<String> {
    use sha2::{Digest, Sha256};
    let hashed = |who: String| {
        let hash = Sha256::digest(who.as_bytes());
        hash.iter().map(|b| format!("{b:02x}")).collect()
    };
    local_gateway::cache_identity(conn)
        .or_else(|| ssh_remote::cache_identity(conn))
        .or_else(|| crate::credentials::oauth_account(conn).map(hashed))
}
