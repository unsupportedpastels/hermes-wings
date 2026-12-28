//! The connection to the provider. The token goes into a header, never into the address, and no
//! error text carries either of them.

use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{
    HeaderValue,
    header::{AUTHORIZATION, SEC_WEBSOCKET_PROTOCOL, USER_AGENT},
};
use url::{Host, Url};

use super::session::{Engine, Grant};
use crate::ws_tunnel::{UpstreamWsStream, open_provider_ws};

/// Whether a token may be sent there: encrypted, or a server on this machine.
fn is_private(url: &Url) -> bool {
    let local = match url.host() {
        Some(Host::Domain(name)) => name == "localhost",
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    url.username().is_empty()
        && url.password().is_none()
        && (url.scheme() == "wss" || (url.scheme() == "ws" && local))
}

/// Opens the call's socket. Blocks. The error is a sentence for the user.
pub fn open(grant: &Grant) -> Result<UpstreamWsStream, String> {
    let vendor = grant.engine.vendor();
    let unusable = || format!("{vendor} sent an address Wings cannot use.");
    let url = Url::parse(&grant.url).map_err(|_| unusable())?;
    if !is_private(&url) {
        return Err(unusable());
    }
    let mut request = url.as_str().into_client_request().map_err(|_| unusable())?;
    let token = &grant.token;
    let (name, value) = match grant.engine {
        Engine::Gemini => (AUTHORIZATION, format!("Token {token}")),
        Engine::ElevenLabs => (
            SEC_WEBSOCKET_PROTOCOL,
            format!("realtime, openai-insecure-api-key.{token}"),
        ),
        // Desktop has to use a protocol name here, as browsers cannot set headers. The WebSocket
        // library ends a connection whose server does not confirm that name.
        Engine::Grok => (AUTHORIZATION, format!("Bearer {token}")),
        Engine::Gpt => return Err(unusable()),
    };
    let mut value =
        HeaderValue::from_str(&value).map_err(|_| format!("{vendor} sent no usable session."))?;
    value.set_sensitive(true);
    let agent = HeaderValue::from_static(crate::http_proxy::WINGS_USER_AGENT);
    request.headers_mut().insert(USER_AGENT, agent);
    request.headers_mut().insert(name, value);
    open_provider_ws(url, request).map_err(|_| format!("Could not connect to {vendor}."))
}

#[cfg(test)]
#[path = "socket_tests.rs"]
mod tests;
