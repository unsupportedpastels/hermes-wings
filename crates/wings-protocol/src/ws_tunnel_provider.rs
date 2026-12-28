//! Dialing, for the gateway's sockets and for a voice provider's.

use tokio_tungstenite::tungstenite::handshake::client::{Request, Response};

use super::*;

/// Connects within [`DIAL_TIMEOUT`], honoring configured proxy rules and `localhost` pinning.
pub(super) async fn dial(
    url: &Url,
    request: Request,
) -> Result<(UpstreamSocket, Response), ProxyError> {
    url.port_or_known_default()
        .ok_or(ProxyError::InvalidUrl("missing gateway port"))?;
    url.host()
        .ok_or(ProxyError::InvalidUrl("missing gateway host"))?;
    let url = url.clone();
    timeout(DIAL_TIMEOUT, async move {
        let io = crate::net_proxy::connect(&url).await.map_err(|e| {
            ProxyError::Transport(match e {
                DialError::Proxy(reason) => reason,
                DialError::Direct(_) => "upstream WebSocket connection failed",
            })
        })?;
        let _ = io.set_nodelay(true);
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_WS_MESSAGE_BYTES))
            .max_frame_size(Some(MAX_WS_MESSAGE_BYTES));
        client_async_tls_with_config(request, io, Some(config), None)
            .await
            .map_err(map_ws_error)
    })
    .await
    .map_err(|_| ProxyError::Transport("upstream WebSocket handshake timed out"))?
}

/// Opens a socket to a voice provider with the headers in `request`. Nothing of the gateway's
/// goes along. Blocks.
pub(crate) fn open_provider_ws(url: Url, request: Request) -> Result<UpstreamWsStream, ProxyError> {
    let (done, opened) = mpsc::sync_channel(1);
    shared_runtime()?.spawn(async move {
        let stream = dial(&url, request).await.map(|(socket, _)| {
            let (out_tx, out_rx) = mpsc::sync_channel(WS_CHANNEL_CAPACITY);
            let (in_tx, in_rx) = mpsc::sync_channel(WS_CHANNEL_CAPACITY);
            spawn_relay(socket, out_rx, in_tx);
            UpstreamWsStream {
                selected_protocol: None,
                outbound: out_tx,
                inbound: in_rx,
            }
        });
        let _ = done.send(stream);
    });
    opened
        .recv()
        .map_err(|_| ProxyError::Transport("websocket runtime worker exited"))?
}
