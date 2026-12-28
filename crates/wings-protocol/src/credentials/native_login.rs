//! The gateway's own name for a browser sign-in, which sign-out needs to end it there too.

use super::{NativeTokenSet, is_valid_token, normalize_base_url, runtime_headers, runtime_oauth};
use reqwest::header::HeaderMap;
use serde_json::{Value, json};
use std::time::Duration;

const LOGIN_ID_HEADER: &str = "x-hermes-login-id";
const LOGOUT_TIMEOUT: Duration = Duration::from_secs(5);

/// The login a token reply belongs to. Older gateways name it in the body only, or not at all.
pub(crate) fn login_id_header(headers: &HeaderMap) -> Option<String> {
    let id = headers.get(LOGIN_ID_HEADER)?.to_str().ok()?.trim();
    is_valid_token(id).then(|| id.to_owned())
}

/// Puts the login a reply's headers name into its body, where the token set is read from.
pub(crate) fn name_login(body: &mut Value, login: Option<String>) {
    if let (Some(fields), Some(id)) = (body.as_object_mut(), login) {
        fields.insert("login_id".into(), id.into());
    }
}

impl NativeTokenSet {
    /// A refresh continues the same login: whatever its reply leaves out stays as it was.
    pub(super) fn continue_from(&mut self, old: &Self) {
        let cloud = self.provider == crate::signin::cloud::AGENT_PROVIDER;
        for (new, old) in [
            (&mut self.refresh_token, &old.refresh_token),
            (&mut self.provider, &old.provider),
            (&mut self.user_id, &old.user_id),
        ] {
            if new.is_empty() {
                new.clone_from(old);
            }
        }
        // A Hermes Cloud pass is another login than the one it replaces.
        if self.login_id.is_empty() && !cloud {
            self.login_id.clone_from(&old.login_id);
        }
    }
}

/// Asks the gateway at `url` to end the sign-in this app holds for it, without waiting for the
/// answer. Call it before the stored sign-in is removed. Does nothing when the gateway never
/// named the login (older gateways) and for Hermes Cloud machines.
pub fn revoke_native_login(url: &str) {
    let base = normalize_base_url(url);
    let held = runtime_oauth(&base)
        .filter(|t| !t.login_id.is_empty() && t.provider != crate::signin::cloud::AGENT_PROVIDER);
    let Some(tokens) = held else {
        return;
    };
    let headers = runtime_headers(&base);
    let ask = move || {
        let _ = revoke(&base, &tokens, &headers);
    };
    let _ = std::thread::Builder::new()
        .name("wings-sign-out".into())
        .spawn(ask);
}

fn revoke(base: &str, tokens: &NativeTokenSet, headers: &[(String, String)]) -> Option<bool> {
    let conn = crate::api::Connection {
        url: base.to_owned(),
        ..Default::default()
    };
    let (mut url, is_http) = crate::http_proxy::validate_gateway_base(&conn).ok()?;
    let prefix = url.path().trim_end_matches('/').to_owned();
    url.set_path(&format!("{prefix}/auth/native/logout"));
    let client = reqwest::blocking::Client::builder();
    // A redirect must never carry the tokens to another address.
    let mut builder = crate::http_proxy::pin_localhost_loopback_blocking(client)
        .user_agent(crate::http_proxy::WINGS_USER_AGENT)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(LOGOUT_TIMEOUT);
    if is_http {
        builder = builder.no_proxy();
    }
    let token = match tokens.refresh_token.as_str() {
        "" => &tokens.access_token,
        refresh => refresh,
    };
    let body = json!({
        "token": token,
        "access_token": tokens.access_token,
        "login_id": tokens.login_id,
    });
    let request = builder.build().ok()?.post(url).json(&body);
    let request = crate::signin::with_runtime_headers(request, headers, true);
    let reply: Value = request.send().ok()?.error_for_status().ok()?.json().ok()?;
    reply["revoked"].as_bool()
}

#[cfg(test)]
#[path = "native_login_tests.rs"]
mod tests;
