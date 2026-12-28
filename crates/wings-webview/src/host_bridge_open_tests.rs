use std::sync::Mutex;

use super::handle_open_external;
use crate::bridge::PortalBridgeToWeb;
use crate::embed::{
    PortalUpstream, UpstreamError, UpstreamResponse, UpstreamWsTicket, WsTicketTarget,
};

#[derive(Default)]
struct TrustingUpstream(Mutex<Vec<String>>);

impl PortalUpstream for TrustingUpstream {
    fn api_request(
        &self,
        _: &str,
        _: &str,
        _: Option<&str>,
        _: &[(String, String)],
        _: &[u8],
    ) -> Result<UpstreamResponse, UpstreamError> {
        Err(UpstreamError::Unsupported("unused".into()))
    }
    fn mint_ws_ticket(&self, _: &WsTicketTarget) -> Result<UpstreamWsTicket, UpstreamError> {
        Err(UpstreamError::Unsupported("unused".into()))
    }
    fn open_external(&self, url: &str) -> Result<(), UpstreamError> {
        self.0.lock().unwrap().push(url.to_string());
        Ok(())
    }
}

#[test]
fn rejects_unadmitted_urls_before_upstream_and_trims_admitted() {
    let up = TrustingUpstream::default();
    let bad_urls = "javascript:alert(1)|data:text/html,hi|file:///etc/passwd|\
        blob:http://127.0.0.1:41937/id|ftp://example.com|mailto:a@example.com|\
        -o||   |http:example.com|https://|https://example.com/\0x|\
        \nhttps://example.com|https://example.com\r\n";
    for bad in bad_urls.split('|') {
        let reply = handle_open_external("ext-bad", bad, &up);
        let ok = matches!(
            reply,
            PortalBridgeToWeb::BridgeResponse {
                ref id,
                ok: false,
                payload: None,
                error: Some(ref e),
            } if id == "ext-bad" && e.code == "forbidden" && e.status == Some(403)
        );
        assert!(ok, "bad={bad:?} reply={reply:?}");
    }
    assert!(up.0.lock().unwrap().is_empty());
    let ok = handle_open_external("ext-ok", "  https://example.com/docs?a=1  ", &up);
    assert!(matches!(
        ok,
        PortalBridgeToWeb::BridgeResponse {
            ok: true,
            error: None,
            ..
        }
    ));
    assert_eq!(
        up.0.lock().unwrap().as_slice(),
        &["https://example.com/docs?a=1"]
    );
}
