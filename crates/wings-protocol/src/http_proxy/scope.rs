//! Names the agent a request is for in its address.
//!
//! The gateway reads the agent from the address or the body and from no header, so a request
//! without it is answered for the gateway's own agent. Same rule as Desktop's
//! `connection-config.ts` `pathWithProfileScope`.

use url::form_urlencoded::{byte_serialize, parse};

use super::{ProxyError, ProxyRequest};

/// The lists below `/api/profiles/` and the methods they take. Anything else there names an agent,
/// also one that is called like a list.
const LISTS: [(&str, &[&str]); 6] = [
    ("active", &["GET", "POST"]),
    ("import", &["POST"]),
    ("projects/tree", &["GET"]),
    ("sessions", &["GET"]),
    ("sessions/pull-requests", &["POST"]),
    ("sessions/sidebar", &["GET"]),
];

fn path_names_agent(method: &str, path: &str) -> bool {
    let rest = path
        .trim_end_matches('/')
        .strip_prefix("/api/profiles/")
        .unwrap_or_default();
    let takes = |methods: &[&str]| {
        methods
            .iter()
            .any(|m| m.eq_ignore_ascii_case(method.trim()))
    };
    !rest.is_empty() && !LISTS.iter().any(|(list, m)| *list == rest && takes(m))
}

/// The query `request` goes out with. An agent the address already names stays.
pub(super) fn agent_query(request: &ProxyRequest) -> Result<Option<String>, ProxyError> {
    let query = request.query.as_deref().unwrap_or_default();
    if query
        .chars()
        .any(|c| c.is_control() || matches!(c, '#' | '\\'))
    {
        return Err(ProxyError::InvalidRequest("query contains forbidden byte"));
    }
    let agent = request.profile.as_deref().unwrap_or_default().trim();
    let whole = |query: &str| Ok((!query.is_empty()).then(|| query.to_owned()));
    if agent.is_empty() || path_names_agent(&request.method, &request.path) {
        return whole(query);
    }
    let mut named = parse(query.as_bytes()).filter(|(key, _)| key == "profile");
    if let Some((_, first)) = named.next() {
        // An empty name means the gateway's own agent, which is not the one asked for.
        return if first.trim().is_empty() {
            Err(ProxyError::InvalidRequest("the request names no agent"))
        } else {
            whole(query)
        };
    }
    let agent: String = byte_serialize(agent.as_bytes()).collect();
    let join = if query.is_empty() { "" } else { "&" };
    whole(&format!("{query}{join}profile={agent}"))
}

#[cfg(test)]
#[path = "scope_tests.rs"]
mod tests;
