//! Agents on another machine, named by machine and agent.
//!
//! A key holds a control character, which no gateway accepts in an agent name, so it never means
//! an agent of this machine. Every request translates it at the last step before the wire, and one
//! that names an unknown machine is refused instead of sent somewhere else.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, MutexGuard};

use serde_json::Value;

use crate::api::Connection;
use crate::http_proxy::{ProxyError, ProxyRequest};

/// Starts every key.
pub const KEY_PREFIX: &str = "fleet\x1f";
const ENCODED_PREFIX: &str = "fleet%1F";
const UNKNOWN: ProxyError = ProxyError::InvalidRequest("the chat's machine is not connected");

static ROUTES: LazyLock<Mutex<HashMap<String, Connection>>> = LazyLock::new(Mutex::default);

fn routes() -> MutexGuard<'static, HashMap<String, Connection>> {
    ROUTES.lock().unwrap_or_else(|e| e.into_inner())
}

/// Names agent `profile` on `machine`.
pub fn encode(machine: &str, profile: &str) -> String {
    format!("{KEY_PREFIX}{machine}\x1f{profile}")
}

/// Reads `(machine, profile)` back, or `None` for an agent of this machine.
pub fn decode(key: &str) -> Option<(&str, &str)> {
    let (machine, profile) = key.strip_prefix(KEY_PREFIX)?.split_once('\x1f')?;
    let whole = !machine.is_empty() && !profile.is_empty() && !profile.contains('\x1f');
    whole.then_some((machine, profile))
}

pub fn is_remote(profile: &str) -> bool {
    profile.starts_with(KEY_PREFIX)
}

/// The agent's name as its own gateway knows it.
pub fn wire_profile(profile: &str) -> &str {
    decode(profile).map_or(profile, |(_, name)| name)
}

/// Remembers how to reach `key` while a chat of it is open.
pub fn register(key: &str, account: &Connection) {
    routes().insert(key.to_owned(), account.clone());
}

/// How to reach `key`, once [`register`] has named it.
pub fn account(key: &str) -> Option<Connection> {
    routes().get(key).cloned()
}

#[cfg(test)]
fn forget(key: &str) {
    routes().remove(key);
}

fn percent_decode(raw: &str) -> Option<String> {
    let query = format!("k={raw}");
    let (_, value) = url::form_urlencoded::parse(query.as_bytes()).next()?;
    Some(value.into_owned())
}

/// Sends a request that names an agent of another machine there, under the agent's own name.
/// Returns `None` for every other request.
pub(crate) fn reroute(
    request: &ProxyRequest,
) -> Result<Option<(Connection, ProxyRequest)>, ProxyError> {
    let query = request.query.as_deref().unwrap_or_default();
    let in_query = query
        .to_ascii_uppercase()
        .contains(&ENCODED_PREFIX.to_ascii_uppercase());
    let in_scope = request.profile.as_deref().is_some_and(is_remote);
    // JSON writes the control character as an escape.
    let in_body = request.body.windows(11).any(|w| w == b"fleet\\u001f");
    if !(in_query || in_scope || in_body) {
        return Ok(None);
    }
    let mut next = request.clone();
    let mut key: Option<String> = None;
    let mut claim = |found: &str| -> Result<String, ProxyError> {
        let (_, name) = decode(found).ok_or(UNKNOWN)?;
        if key.get_or_insert_with(|| found.to_owned()) != found {
            return Err(ProxyError::InvalidRequest("one request names two machines"));
        }
        Ok(name.to_owned())
    };
    if in_scope {
        let scope = request.profile.as_deref().unwrap_or_default();
        next.profile = Some(claim(scope)?);
    }
    if in_query {
        let mut parts = Vec::new();
        for part in query.split('&') {
            let value = part.strip_prefix("profile=").and_then(percent_decode);
            match value.filter(|v| is_remote(v)) {
                Some(found) => {
                    let name = claim(&found)?;
                    let name: String =
                        url::form_urlencoded::byte_serialize(name.as_bytes()).collect();
                    parts.push(format!("profile={}", name.replace('+', "%20")));
                }
                None => parts.push(part.to_owned()),
            }
        }
        next.query = Some(parts.join("&"));
    }
    if in_body {
        let mut body: Value = serde_json::from_slice(&request.body).map_err(|_| UNKNOWN)?;
        if let Some(found) = body["profile"].as_str().filter(|p| is_remote(p)) {
            body["profile"] = claim(found)?.into();
            next.body = serde_json::to_vec(&body).map_err(|_| UNKNOWN)?;
        }
    }
    let Some(key) = key else {
        // The key only appears in some text the user wrote.
        return Ok(None);
    };
    // The saved machine id belongs to this app, not to that gateway.
    next.connection_id = None;
    let account = routes().get(&key).cloned().ok_or(UNKNOWN)?;
    Ok(Some((account, next)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(url: &str) -> Connection {
        Connection {
            url: url.into(),
            token: "synthetic".into(),
            ..Connection::default()
        }
    }

    #[test]
    fn requests_go_to_the_machine_they_name_under_the_agents_own_name() {
        let (east, west) = (
            encode("t-east", "work space"),
            encode("t-west", "work space"),
        );
        register(&east, &account("https://east.invalid"));
        register(&west, &account("https://west.invalid"));
        let encoded: String = url::form_urlencoded::byte_serialize(west.as_bytes()).collect();
        for request in [
            ProxyRequest {
                profile: Some(west.clone()),
                ..Default::default()
            },
            ProxyRequest {
                query: Some(format!("a=1&profile={encoded}")),
                ..Default::default()
            },
            ProxyRequest {
                body: serde_json::to_vec(&serde_json::json!({ "profile": west })).unwrap(),
                ..Default::default()
            },
        ] {
            let (to, sent) = reroute(&request).unwrap().expect("rerouted");
            assert_eq!(to.url, "https://west.invalid");
            assert!(!format!("{sent:?}").contains("fleet"));
            let query = sent.query.unwrap_or_default();
            assert!(
                query.is_empty() || query == "a=1&profile=work%20space",
                "{query}"
            );
            let body = String::from_utf8(sent.body).unwrap();
            assert!(
                body.is_empty() || body == r#"{"profile":"work space"}"#,
                "{body}"
            );
        }
    }

    #[test]
    fn unknown_and_mixed_machines_are_refused_and_local_agents_untouched() {
        let ask = |profile: Option<String>, body: Value| ProxyRequest {
            profile,
            body: serde_json::to_vec(&body).unwrap(),
            ..Default::default()
        };
        let known = encode("t-known", "a");
        register(&known, &account("https://known.invalid"));
        assert!(reroute(&ask(Some(encode("t-gone", "a")), Value::Null)).is_err());
        let two = ask(
            Some(known.clone()),
            serde_json::json!({ "profile": encode("t-gone", "a") }),
        );
        assert!(reroute(&two).is_err());
        forget(&known);
        assert!(reroute(&ask(Some(known.clone()), Value::Null)).is_err());
        assert!(
            reroute(&ask(Some("a".into()), Value::Null))
                .unwrap()
                .is_none()
        );
        // A chat title that quotes a key is only text.
        let title = serde_json::json!({ "title": known });
        assert!(reroute(&ask(Some("a".into()), title)).unwrap().is_none());
    }

    #[test]
    fn keys_round_trip() {
        assert_eq!(decode(&encode("m", "p")), Some(("m", "p")));
        for bad in [
            "p",
            "fleet\x1fm",
            "fleet\x1f\x1fp",
            "fleet\x1fm\x1f",
            "fleet\x1fm\x1fp\x1fq",
        ] {
            assert_eq!(decode(bad), None);
        }
        assert_eq!(
            (wire_profile("p"), wire_profile(&encode("m", "p"))),
            ("p", "p")
        );
    }
}
