//! Which gateway a page's request goes to.

use serde_json::json;
use wings_protocol::http_proxy::{HttpProxyClient, ProxyRequest};
use wings_webview::embed::UpstreamError;

use super::GatewayPortalUpstream;
use crate::live_project::live_project_glue::version_status;

/// The client for a request that names another saved machine; `None` for the connected gateway.
///
/// No gateway reads the machine or the agent from a header, so a request whose machine is not
/// known, or whose name could not be used, would change an agent of the connected gateway.
pub(super) fn other(
    up: &GatewayPortalUpstream,
    headers: &[(String, String)],
    request: &ProxyRequest,
) -> Result<Option<HttpProxyClient>, UpstreamError> {
    let refused = |why: &str| Err(UpstreamError::InvalidRequest(why.to_owned()));
    let lost = |name: &str, used: &Option<String>| {
        let mut named = headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case(name));
        used.is_none() && named.any(|(_, value)| !value.trim().is_empty())
    };
    if lost("x-hermes-profile", &request.profile)
        || lost("x-hermes-connection-id", &request.connection_id)
    {
        return refused("the request's agent or machine cannot be named");
    }
    let Some(id) = request.connection_id.as_deref() else {
        return Ok(None);
    };
    if id.eq_ignore_ascii_case("local") || up.defaults.is_own_id(id) {
        return Ok(None);
    }
    let scope = [json!({ "connectionId": id })];
    match version_status::scoped_client(up, &scope) {
        Some(client) => Ok(Some(client)),
        None => refused("the request's machine is not connected"),
    }
}

#[cfg(test)]
#[path = "upstream_machine_tests.rs"]
mod tests;
