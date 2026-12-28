//! Optional per-request, non-retaining measurement of an oversized reply.
use super::{
    ConditionalResponse, HttpProxyClient, ProxyError, ProxyRequest, normalize_response_limit, pool,
    send_request_inner,
};

pub(super) struct Overrun {
    inspect: fn(&[u8]) -> usize,
    value: usize,
}

impl Overrun {
    pub(super) fn measure(&mut self, body: &[u8], excess: usize) {
        self.value = (self.inspect)(&body[..excess.min(body.len()).min(16 * 1024)]);
    }
}

impl HttpProxyClient {
    pub(crate) async fn forward_measured(
        &self,
        request: &ProxyRequest,
        max_response_bytes: usize,
        inspect: fn(&[u8]) -> usize,
        measured: &mut usize,
    ) -> Result<ConditionalResponse, ProxyError> {
        let cap = normalize_response_limit(&request.path, max_response_bytes)?;
        let (conn, req) = (self.connection.clone(), request.clone());
        let (out, value) = pool::run_on_pool(async move {
            let mut over = Overrun { inspect, value: 0 };
            let out = send_request_inner(None, &conn, &req, cap, false, Some(&mut over)).await;
            (out, over.value)
        })
        .await?;
        *measured = value;
        out
    }
}
