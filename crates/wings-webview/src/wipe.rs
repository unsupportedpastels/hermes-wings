//! Clears API keys and sign-in codes from memory once the page's request with them was sent.
//!
//! It covers every copy Wings makes itself. The web engine's and the HTTP library's own buffers
//! are out of reach.

use serde_json::Value;
use wings_protocol::secret::{self, SECRET_PATHS};

use crate::DeferredBridgeOp;
use crate::bridge::PortalBridgeFromWeb;

fn has_secret(request: &Value) -> bool {
    let target = request["path"].as_str().or(request["url"].as_str());
    target.is_some_and(|path| SECRET_PATHS.iter().any(|p| path.trim().starts_with(p)))
        && !request["body"].is_null()
}

fn request(value: &mut Value) {
    if has_secret(value) {
        secret::wipe_value(&mut value["body"]);
    }
}

/// The message as the page sent it.
pub fn payload(text: &mut String) {
    if SECRET_PATHS.iter().any(|path| text.contains(path)) {
        secret::wipe_string(text);
    }
}

/// The same message after it was read.
pub fn message(message: &mut PortalBridgeFromWeb) {
    if let PortalBridgeFromWeb::ApiRequest { request: value, .. } = message {
        request(value);
    }
}

/// The work made from it.
pub fn op(op: &mut DeferredBridgeOp) {
    if let DeferredBridgeOp::Api { request: value, .. } = op {
        request(value);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_key_is_gone_from_every_step_of_its_request() {
        let sent = json!({ "path": "/api/env", "method": "PUT", "body": { "key": "X_API_KEY", "value": "synthetic-key" } });
        let raw =
            json!({ "type": "guest.api", "payload": { "id": "1", "request": sent } }).to_string();
        let mut text = raw.clone();
        payload(&mut text);
        assert!(text.is_empty());
        let mut read: PortalBridgeFromWeb = serde_json::from_str(&raw).unwrap();
        message(&mut read);
        assert!(!format!("{read:?}").contains("synthetic-key"));
        let mut work = DeferredBridgeOp::Api {
            id: "1".into(),
            request: sent,
        };
        op(&mut work);
        assert!(!format!("{work:?}").contains("synthetic-key"));
    }

    #[test]
    fn other_requests_are_left_alone() {
        let sent = json!({ "path": "/api/config", "body": { "value": "kept" } });
        let mut work = DeferredBridgeOp::Api {
            id: "1".into(),
            request: sent,
        };
        op(&mut work);
        assert!(format!("{work:?}").contains("kept"));
        let mut text = "{\"path\":\"/api/config\"}".to_owned();
        payload(&mut text);
        assert!(!text.is_empty());
    }
}
