//! Signs requests to an SSH machine. A shared gateway takes a new one-use
//! ticket for each request; a private server takes its session token. Neither
//! is ever stored in a [`Connection`].

use super::{Entry, Login, find, lock};
use crate::api::Connection;
use crate::gateway_auth::{TICKET_HEADER, WsAuth};
use url::Url;

const NOT_OPEN: &str = "The SSH connection is not open";
const REFUSED: &str = "The machine refused this request";

fn login(entry: &Entry) -> Result<Login, &'static str> {
    let tunnel = lock(&entry.tunnel);
    tunnel.as_ref().map(|t| t.login.clone()).ok_or(NOT_OPEN)
}
fn machine(conn: &Connection) -> Option<std::sync::Arc<Entry>> {
    (!conn.oauth && conn.token.is_empty())
        .then(|| find(&conn.url))
        .flatten()
}

/// `true` when `conn` is an open SSH machine, which signs its requests.
pub(crate) fn signs(conn: &Connection) -> bool {
    machine(conn).is_some()
}

/// The saved id of the machine behind `conn`.
pub(crate) fn machine_id(conn: &Connection) -> Option<String> {
    let entry = machine(conn)?;
    let id = lock(&entry.machine).id.clone();
    Some(id)
}

/// Names the gateway on the machine behind `conn`; a private server counts as its own.
pub(crate) fn cache_identity(conn: &Connection) -> Option<String> {
    use sha2::{Digest, Sha256};
    let entry = machine(conn)?;
    let tunnel = lock(&entry.tunnel).clone()?;
    let gateway = match &tunnel.login {
        Login::Tickets(_) => tunnel.instance.as_str(),
        Login::Token(token) => token,
    };
    let id = lock(&entry.machine).id.clone();
    let hash = Sha256::digest(format!("{id}\n{gateway}"));
    Some(hash.iter().map(|b| format!("{b:02x}")).collect())
}

/// The grant Hermes Desktop asks for, by route.
fn purpose(path: &str, method: &str) -> &'static str {
    let (path, verb) = (path.trim_end_matches('/'), method.to_ascii_uppercase());
    if verb == "POST" && path == "/api/profiles" {
        return "native-profile-create";
    }
    match path.strip_prefix("/api/profiles/") {
        Some("active" | "import" | "sessions" | "") | None => "native-http",
        Some(name) if !name.contains('/') && matches!(&*verb, "PATCH" | "DELETE") => {
            "native-profile-registry"
        }
        Some(_) => "native-http",
    }
}
fn query_profile(url: &Url) -> Option<String> {
    let mut pairs = url.query_pairs();
    let hit = pairs.find(|(k, _)| k == "profile")?;
    Some(hit.1.into_owned())
}
fn named(profile: Option<String>) -> Option<String> {
    profile
        .map(|p| p.trim().to_owned())
        .filter(|p| !p.is_empty() && p != "current")
}

/// The header that signs one request; `None` when `conn` is no SSH machine.
pub(crate) async fn http_auth(
    conn: &Connection,
    method: &str,
    url: &Url,
    profile: Option<&str>,
) -> Option<Result<(&'static str, String), &'static str>> {
    let login = match login(&*machine(conn)?) {
        Ok(login) => login,
        Err(e) => return Some(Err(e)),
    };
    let tickets = match login {
        Login::Token(token) => return Some(Ok(("x-hermes-session-token", token))),
        Login::Tickets(t) => t,
    };
    let profile = named(profile.map(str::to_owned).or_else(|| query_profile(url)));
    let ticket = tickets.mint(purpose(url.path(), method), profile).await;
    Some(match ticket {
        Ok(ticket) => Ok((TICKET_HEADER, ticket)),
        Err(_) => Err(REFUSED),
    })
}

/// Signs a gateway or voice socket; `None` for other sockets and machines.
pub(crate) async fn ws_auth(conn: &Connection, url: &Url) -> Option<Result<WsAuth, &'static str>> {
    let entry = machine(conn)?;
    let login = match login(&entry) {
        Ok(login) => login,
        Err(e) => return Some(Err(e)),
    };
    let tickets = match login {
        Login::Token(token) => return Some(Ok(WsAuth::Token(token))),
        Login::Tickets(t) => t,
    };
    if url.path() != "/api/ws" && !url.path().starts_with("/api/audio/") {
        return None;
    }
    let ticket = tickets.mint("interactive", None).await;
    Some(ticket.map(WsAuth::Ticket).map_err(|_| REFUSED))
}
