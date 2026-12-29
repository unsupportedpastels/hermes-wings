//! Remote gateway URL auto-probe and connection test helpers.
//! Mirrors Desktop's `probeRemoteAuthMode` (`global-remote-session-route.ts`)
//! and `testDesktopConnectionConfig` (`main.ts`).
use crate::credentials::normalize_base_url;
use crate::http_proxy::{is_graphic_token, is_reserved_runtime_header};
use reqwest::blocking::Client;
use serde_json::Value;
use std::io::Read;
use std::time::Duration;
use url::Url;

const PROBE_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_PROBE_RESPONSE_BYTES: u64 = 256 * 1024;
const SIGN_IN_REJECTED: &str = "Your sign-in expired or was declined. Sign in again.";
const AUTH_REJECTED: &str = "Authentication failed. Check your sign-in or session token.";
pub const DEFAULT_IDENTITY_PROVIDER: &str = "your identity provider";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AuthProvider {
    pub name: String,
    pub display_name: String,
    pub supports_password: bool,
}

impl AuthProvider {
    /// Serializes to the `519585b` `DesktopAuthProvider` JSON shape.
    pub fn to_desktop_json(&self) -> Value {
        serde_json::json!({
            "name": self.name,
            "displayName": self.display_name,
            "supportsPassword": self.supports_password,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DetectedAuth {
    #[default]
    Unknown,
    OAuth,
    Token,
}

impl DetectedAuth {
    /// Returns the `519585b` `DesktopConnectionProbeResult.authMode` literal
    /// (`"oauth"`, `"token"`, or `"unknown"`).
    pub const fn as_desktop_str(self) -> &'static str {
        match self {
            Self::OAuth => "oauth",
            Self::Token => "token",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ProbeResult {
    pub base_url: String,
    pub reachable: bool,
    pub auth_mode: DetectedAuth,
    pub auth_flows: Vec<String>,
    pub auth_providers: Vec<String>,
    pub providers: Vec<AuthProvider>,
    pub version: Option<String>,
    pub error: Option<String>,
}

impl ProbeResult {
    /// Mirrors Desktop's `statusSupportsNativeFlow`.
    pub fn supports_native_pkce(&self) -> bool {
        self.auth_flows.iter().any(|flow| flow == "native_pkce")
    }

    /// Serializes to the `519585b` `DesktopConnectionProbeResult` JSON shape.
    pub fn to_desktop_json(&self) -> Value {
        serde_json::json!({
            "baseUrl": self.base_url,
            "reachable": self.reachable,
            "authMode": self.auth_mode.as_desktop_str(),
            "providers": self
                .providers
                .iter()
                .map(AuthProvider::to_desktop_json)
                .collect::<Vec<_>>(),
            "version": self.version,
            "error": self.error,
        })
    }

    /// Mirrors Desktop's `deriveRemoteAuthProviderShape`:
    /// password-only when EVERY advertised provider supports password.
    pub fn provider_shape(&self) -> (bool, String) {
        if self.providers.is_empty() {
            return (false, DEFAULT_IDENTITY_PROVIDER.to_owned());
        }
        let is_password = self.providers.iter().all(|p| p.supports_password);
        let label = self
            .providers
            .iter()
            .find_map(|p| {
                let s = if !p.display_name.trim().is_empty() {
                    p.display_name.trim()
                } else {
                    p.name.trim()
                };
                (!s.is_empty()).then(|| s.to_owned())
            })
            .unwrap_or_else(|| DEFAULT_IDENTITY_PROVIDER.to_owned());
        (is_password, label)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TestResult {
    pub base_url: String,
    pub version: Option<String>,
}

impl TestResult {
    /// Serializes to the `519585b` `DesktopConnectionTestResult` JSON shape.
    pub fn to_desktop_json(&self) -> Value {
        serde_json::json!({
            "ok": true,
            "reachable": true,
            "baseUrl": self.base_url,
            "version": self.version,
            "error": Value::Null,
        })
    }
}

fn probe_error(base_url: String, error: String) -> ProbeResult {
    ProbeResult {
        base_url,
        error: Some(error),
        ..ProbeResult::default()
    }
}

fn string_list(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::trim).filter(|s| !s.is_empty()))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn build_client(base_url: &str) -> Result<Client, String> {
    let mut builder = crate::http_proxy::pin_localhost_loopback_blocking(Client::builder())
        .user_agent(crate::http_proxy::WINGS_USER_AGENT)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(PROBE_TIMEOUT);
    if base_url.starts_with("http://") {
        builder = builder.no_proxy();
    }
    builder
        .build()
        .map_err(|_| "Could not initialize HTTP client.".to_owned())
}

fn apply_headers(
    mut req: reqwest::blocking::RequestBuilder,
    headers: &[(String, String)],
) -> reqwest::blocking::RequestBuilder {
    for (k, v) in headers {
        if is_reserved_runtime_header(k) || k.eq_ignore_ascii_case("cookie") {
            continue;
        }
        if let (Ok(name), Ok(mut val)) = (
            reqwest::header::HeaderName::from_bytes(k.as_bytes()),
            reqwest::header::HeaderValue::from_str(v),
        ) {
            val.set_sensitive(true);
            req = req.header(name, val);
        }
    }
    req
}

fn read_json_object(resp: reqwest::blocking::Response) -> Option<Value> {
    if resp
        .content_length()
        .is_some_and(|n| n > MAX_PROBE_RESPONSE_BYTES)
    {
        return None;
    }
    let mut bytes = Vec::new();
    resp.take(MAX_PROBE_RESPONSE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_PROBE_RESPONSE_BYTES {
        return None;
    }
    serde_json::from_slice::<Value>(&bytes)
        .ok()
        .filter(Value::is_object)
}

fn apply_auth(
    req: reqwest::blocking::RequestBuilder,
    oauth: bool,
    token: &str,
) -> Result<reqwest::blocking::RequestBuilder, String> {
    if token.is_empty() {
        return Ok(req);
    }
    if !is_graphic_token(token) {
        return Err("Authentication token contains invalid characters.".to_owned());
    }
    let (name, raw) = if oauth {
        ("authorization", format!("Bearer {token}"))
    } else {
        ("x-hermes-session-token", token.to_owned())
    };
    let mut val = reqwest::header::HeaderValue::from_str(&raw)
        .map_err(|_| "Authentication token contains invalid characters.".to_owned())?;
    val.set_sensitive(true);
    Ok(req.header(name, val))
}

pub fn validate_probe_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains(['@', '?', '#', '\\', '%'])
        || trimmed.split('/').any(|s| matches!(s, "." | ".."))
        || trimmed.chars().any(char::is_control)
    {
        return Err("Enter a valid http(s) gateway URL.".into());
    }
    let parsed =
        Url::parse(trimmed).map_err(|_| "Enter a valid http(s) gateway URL.".to_owned())?;
    if parsed.host_str().is_none() {
        return Err("Enter a valid http(s) gateway URL.".into());
    }
    let loopback = matches!(parsed.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"));
    if parsed.scheme() != "https" && !(parsed.scheme() == "http" && loopback) {
        return Err("Use HTTPS for remote gateways (HTTP is only supported on loopback).".into());
    }
    Ok(normalize_base_url(trimmed))
}

/// Probe `GET {base}/api/status` and (when auth_required) `GET {base}/api/auth/providers`.
/// Never sends credentials. Mirrors Desktop's `probeRemoteAuthMode`.
pub fn probe_remote_auth(raw_url: &str, headers: &[(String, String)]) -> ProbeResult {
    let base_url = match validate_probe_url(raw_url) {
        Ok(u) => u,
        Err(e) => {
            let trimmed = raw_url.trim();
            let safe = (!trimmed.contains('\\') && !trimmed.chars().any(char::is_control))
                .then(|| Url::parse(trimmed).ok())
                .flatten()
                .filter(|u| {
                    matches!(u.scheme(), "http" | "https")
                        && !u.cannot_be_a_base()
                        && u.host_str().is_some()
                })
                .map(|_| normalize_base_url(trimmed))
                .unwrap_or_default();
            return probe_error(safe, e);
        }
    };
    let client = match build_client(&base_url) {
        Ok(c) => c,
        Err(e) => return probe_error(base_url, e),
    };
    let status_res = apply_headers(client.get(format!("{base_url}/api/status")), headers).send();
    let status_body: Value = match status_res {
        Ok(resp) if resp.status().is_success() => match read_json_object(resp) {
            Some(v) => v,
            None => {
                return probe_error(base_url, "Gateway returned invalid status JSON.".into());
            }
        },
        Ok(resp) => {
            return probe_error(base_url, format!("HTTP {}", resp.status().as_u16()));
        }
        Err(e) => {
            let msg = if e.is_timeout() {
                "Request timed out."
            } else {
                "Could not reach the gateway."
            };
            return probe_error(base_url, msg.into());
        }
    };

    let auth_required = status_body["auth_required"].as_bool().unwrap_or(false);
    let auth_flows = string_list(&status_body["auth_flows"]);
    let auth_providers = string_list(&status_body["auth_providers"]);
    let version = status_body["version"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned);
    let mut providers = Vec::new();
    if auth_required
        && let Ok(resp) = apply_headers(
            client.get(format!("{base_url}/api/auth/providers")),
            headers,
        )
        .send()
        && resp.status().is_success()
        && let Some(body) = read_json_object(resp)
        && let Some(list) = body["providers"].as_array()
    {
        for p in list {
            let Some(name) = p["name"].as_str().filter(|s| !s.trim().is_empty()) else {
                continue;
            };
            let display_name = p["display_name"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(name)
                .to_owned();
            let supports_password = p["supports_password"].as_bool().unwrap_or(false);
            providers.push(AuthProvider {
                name: name.to_owned(),
                display_name,
                supports_password,
            });
        }
    }

    ProbeResult {
        base_url,
        reachable: true,
        auth_mode: if auth_required {
            DetectedAuth::OAuth
        } else {
            DetectedAuth::Token
        },
        auth_flows,
        auth_providers,
        providers,
        version,
        error: None,
    }
}

fn send_authed(
    req: reqwest::blocking::RequestBuilder,
    headers: &[(String, String)],
    oauth: bool,
    token: &str,
    net_err: &str,
) -> Result<reqwest::blocking::Response, String> {
    apply_auth(apply_headers(req, headers), oauth, token)?
        .send()
        .map_err(|_| net_err.to_owned())
}

/// Whether `error` of a connection test means that the same credentials will never work.
pub fn credentials_rejected(error: &str) -> bool {
    matches!(error, SIGN_IN_REJECTED | AUTH_REJECTED)
}

/// Test a remote connection through its real auth path (`/api/status` plus
/// `POST /api/auth/ws-ticket` for OAuth or `GET /api/auth/me` via
/// `X-Hermes-Session-Token` for session-token mode).
pub fn test_remote_connection(
    raw_url: &str,
    oauth: bool,
    token: &str,
    headers: &[(String, String)],
) -> Result<TestResult, String> {
    let base_url = validate_probe_url(raw_url)?;
    if !token.is_ascii() || token.chars().any(char::is_control) {
        return Err("Authentication token contains invalid characters.".to_owned());
    }
    let client = build_client(&base_url)?;
    let token = token.trim();
    let resp = send_authed(
        client.get(format!("{base_url}/api/status")),
        headers,
        oauth,
        token,
        "Could not reach the remote machine.",
    )?;
    let code = resp.status().as_u16();
    if matches!(code, 401 | 403) {
        return Err(AUTH_REJECTED.into());
    }
    if !resp.status().is_success() {
        return Err(format!("Remote machine returned HTTP {code}."));
    }
    let body = read_json_object(resp)
        .ok_or_else(|| "Invalid status response from remote machine.".to_owned())?;
    let version = body["version"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned);

    if oauth {
        if token.is_empty() {
            return Err("Sign in before testing this machine that uses OAuth.".into());
        }
        let req = client
            .post(format!("{base_url}/api/auth/ws-ticket"))
            .header(reqwest::header::CONTENT_LENGTH, 0);
        let ticket_resp = send_authed(
            req,
            headers,
            true,
            token,
            "Could not verify WebSocket sign-in ticket.",
        )?;
        let tcode = ticket_resp.status().as_u16();
        if matches!(tcode, 401 | 403) {
            return Err(SIGN_IN_REJECTED.into());
        }
        if !ticket_resp.status().is_success() {
            return Err(format!("WebSocket ticket check failed (HTTP {tcode})."));
        }
        if read_json_object(ticket_resp).and_then(|v| v["ticket"].as_str().map(|s| !s.is_empty()))
            != Some(true)
        {
            return Err("Invalid WebSocket ticket response from remote machine.".into());
        }
    } else {
        if token.is_empty() {
            return Err("Enter a session token before testing this machine.".into());
        }
        let me_resp = send_authed(
            client.get(format!("{base_url}/api/auth/me")),
            headers,
            false,
            token,
            "Could not verify session token.",
        )?;
        let mcode = me_resp.status().as_u16();
        if matches!(mcode, 401 | 403) {
            return Err(AUTH_REJECTED.into());
        }
        if !me_resp.status().is_success() {
            return Err(format!("Session token check failed (HTTP {mcode})."));
        }
        if read_json_object(me_resp).is_none() {
            return Err("Invalid session token response from remote machine.".into());
        }
    }

    Ok(TestResult { base_url, version })
}

#[cfg(test)]
mod audit_tests;
#[cfg(test)]
#[path = "remote_probe_tests.rs"]
mod b9_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    fn bind() -> (TcpListener, String) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let b = format!("http://{}", l.local_addr().unwrap());
        (l, b)
    }

    fn serve_status(l: &TcpListener, expected_prefix: &str, status: &str, body: Value) -> String {
        let mut s = crate::tests::accept_request(l);
        let mut r = BufReader::new(&mut s);
        let mut req = String::new();
        while !req.ends_with("\r\n\r\n") {
            assert_ne!(r.read_line(&mut req).unwrap(), 0, "short request");
        }
        assert!(req.starts_with(expected_prefix), "got {req}");
        let p = body.to_string();
        write!(
            s,
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{p}",
            p.len()
        )
        .unwrap();
        req
    }

    fn ok(l: &TcpListener, p: &str, body: Value) {
        serve_status(l, p, "200 OK", body);
    }

    #[test]
    fn validate_probe_url_normalizes_and_enforces_https_or_loopback() {
        for (raw, want) in [
            (
                "https://gateway.example.test",
                "https://gateway.example.test",
            ),
            (
                "https://gateway.example.test/",
                "https://gateway.example.test",
            ),
            (
                "https://GATEWAY.EXAMPLE.TEST:443/hermes/",
                "https://gateway.example.test/hermes",
            ),
            (
                "http://127.0.0.1:8642/hermes/",
                "http://127.0.0.1:8642/hermes",
            ),
            ("http://localhost:8642/", "http://localhost:8642"),
            ("http://[::1]:8642/", "http://[::1]:8642"),
        ] {
            assert_eq!(validate_probe_url(raw).as_deref(), Ok(want));
        }
        for bad in [
            "",
            "   ",
            "http://198.51.100.10:8642",
            "http://gateway.example.test:8642",
            "ftp://127.0.0.1:8642",
            "https://user@gateway.example.test",
            "https://gateway.example.test/?q=1",
            "https://gateway.example.test/#frag",
            "https://gateway.example.test\\x",
            "https://gateway.example.test\n/hermes",
        ] {
            assert!(validate_probe_url(bad).is_err(), "accepted {bad:?}");
        }
    }

    #[test]
    fn probe_matches_live_remote_gateway_shape_and_desktop_json() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let raw_base = format!("http://{}/hermes/", listener.local_addr().unwrap());
        let expected_base = format!("http://{}/hermes", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let status_req = serve_status(
                &listener,
                "GET /hermes/api/status ",
                "200 OK",
                json!({
                    "version": "1.0.4",
                    "release_date": "2026.9.24",
                    "gateway_running": true,
                    "gateway_state": "running",
                    "auth_required": true,
                    "auth_providers": ["nous"],
                    "auth_flows": ["cookie", "native_pkce"],
                    "components": {
                        "gateway": {"status": "ok", "state": "running"},
                        "dashboard": {"status": "ok", "recent_unhandled_errors": 0, "last_error_at": null, "selftest": "unknown"},
                        "storage": {"status": "ok"},
                        "platforms": {"status": "ok", "configured": 7, "connected": 7}
                    },
                    "overall": "ok"
                }),
            );
            let lo = status_req.to_ascii_lowercase();
            assert!(!lo.contains("authorization:") && !lo.contains("x-hermes-session-token:"));
            ok(
                &listener,
                "GET /hermes/api/auth/providers ",
                json!({"providers": [{"name": "nous", "display_name": "Nous Research", "supports_password": false}]}),
            );
        });
        let r = probe_remote_auth(&raw_base, &[]);
        handle.join().unwrap();
        assert_eq!(r.base_url, expected_base);
        assert!(r.reachable && r.supports_native_pkce());
        assert_eq!(r.auth_mode, DetectedAuth::OAuth);
        assert_eq!(r.auth_providers, vec!["nous".to_owned()]);
        assert_eq!(
            r.auth_flows,
            vec!["cookie".to_owned(), "native_pkce".to_owned()]
        );
        assert_eq!(r.version.as_deref(), Some("1.0.4"));
        assert_eq!(r.provider_shape(), (false, "Nous Research".to_owned()));
        assert_eq!(
            r.to_desktop_json(),
            json!({"baseUrl": expected_base, "reachable": true, "authMode": "oauth", "providers": [{"name": "nous", "displayName": "Nous Research", "supportsPassword": false}], "version": "1.0.4", "error": null})
        );
        let ep = probe_remote_auth("http://198.51.100.10:8642/", &[]);
        let ej = ep.to_desktop_json();
        assert_eq!(ep.auth_mode, DetectedAuth::Unknown);
        assert_eq!(
            (&ej["reachable"], &ej["authMode"], &ej["baseUrl"]),
            (
                &json!(false),
                &json!("unknown"),
                &json!("http://198.51.100.10:8642")
            )
        );
        assert_eq!(ej["providers"], json!([]));
        assert!(ej["version"].is_null() && ej["error"].as_str().is_some_and(|s| !s.is_empty()));
    }

    #[test]
    fn probe_detects_oauth_provider_and_version() {
        let (l, base) = bind();
        let h = std::thread::spawn(move || {
            ok(
                &l,
                "GET /api/status ",
                json!({"auth_required": true, "version": "0.9.4"}),
            );
            ok(
                &l,
                "GET /api/auth/providers ",
                json!({"providers": [{"name": "nous", "display_name": "Nous Research", "supports_password": false}]}),
            );
        });
        let r = probe_remote_auth(&base, &[]);
        h.join().unwrap();
        assert!(r.reachable && r.auth_mode == DetectedAuth::OAuth);
        assert_eq!(r.version.as_deref(), Some("0.9.4"));
        assert_eq!(r.provider_shape(), (false, "Nous Research".to_owned()));
    }

    #[test]
    fn probe_detects_token_mode_when_auth_not_required() {
        let (l, base) = bind();
        let h = std::thread::spawn(move || {
            ok(
                &l,
                "GET /api/status ",
                json!({"auth_required": false, "version": "0.9.5"}),
            );
        });
        let r = probe_remote_auth(&base, &[]);
        h.join().unwrap();
        assert!(r.reachable && r.auth_mode == DetectedAuth::Token);
        assert_eq!(r.version.as_deref(), Some("0.9.5"));
    }

    #[test]
    fn test_connection_verifies_status_and_ws_ticket() {
        let (l, base) = bind();
        let h = std::thread::spawn(move || {
            ok(
                &l,
                "GET /api/status ",
                json!({"auth_required": true, "version": "1.2.3"}),
            );
            ok(&l, "POST /api/auth/ws-ticket ", json!({"ticket": "abc123"}));
        });
        let r = test_remote_connection(&base, true, "bearer-ok", &[]).unwrap();
        h.join().unwrap();
        assert_eq!(
            (r.base_url.as_str(), r.version.as_deref()),
            (base.as_str(), Some("1.2.3"))
        );
        assert_eq!(
            r.to_desktop_json(),
            json!({"ok": true, "reachable": true, "baseUrl": base, "version": "1.2.3", "error": null})
        );
    }

    #[test]
    fn test_connection_token_mode_uses_header_and_verifies_auth_me() {
        let (l, root) = bind();
        let base = format!("{root}/hermes");
        let h = std::thread::spawn(move || {
            let st_body = json!({"auth_required": false, "version": "1.0.4"});
            let s1 = serve_status(&l, "GET /hermes/api/status ", "200 OK", st_body.clone());
            assert!(!s1.contains("token="));
            assert!(
                s1.to_ascii_lowercase()
                    .contains("x-hermes-session-token: tok-valid\r\n")
            );
            let me_body = json!({"user_id": "local", "email": "", "display_name": "Local", "org_id": "", "provider": "loopback", "expires_at": 0});
            let s2 = serve_status(&l, "GET /hermes/api/auth/me ", "200 OK", me_body);
            assert!(
                s2.to_ascii_lowercase()
                    .contains("x-hermes-session-token: tok-valid\r\n")
            );
            ok(&l, "GET /hermes/api/status ", st_body);
            let unauth = json!({"detail": "Unauthorized"});
            serve_status(&l, "GET /hermes/api/auth/me ", "401 Unauthorized", unauth);
        });
        let res = test_remote_connection(&format!("{base}/"), false, "tok-valid", &[]).unwrap();
        let want = json!({"ok": true, "reachable": true, "baseUrl": base, "version": "1.0.4", "error": null});
        assert_eq!(
            (res.base_url.as_str(), res.to_desktop_json()),
            (base.as_str(), want)
        );
        let err = test_remote_connection(&base, false, "tok-wrong", &[]).unwrap_err();
        assert!(err.contains("Authentication failed"));
        h.join().unwrap();
    }

    #[test]
    fn test_connection_oauth_sends_bearer_and_rejects_expired_ticket() {
        let (l, base) = bind();
        let auth = format!("{}: {} tok-oauth\r\n", "authorization", "bearer");
        let h = std::thread::spawn(move || {
            let st_b = json!({"auth_required": true, "version": "1.0.4"});
            let s1 = serve_status(&l, "GET /api/status ", "200 OK", st_b);
            assert!(s1.to_ascii_lowercase().contains(&auth));
            let tk_b = json!({"error": "session_expired", "detail": "Unauthorized"});
            let s2 = serve_status(&l, "POST /api/auth/ws-ticket ", "401 Unauthorized", tk_b);
            assert!(s2.to_ascii_lowercase().contains(&auth));
        });
        let err = test_remote_connection(&base, true, "tok-oauth", &[]).unwrap_err();
        assert!(err.contains("expired") && credentials_rejected(&err));
        h.join().unwrap();
        let tr = TestResult {
            base_url: "https://gateway.example.test".into(),
            version: None,
        };
        assert_eq!(tr.to_desktop_json()["version"], Value::Null);
    }

    #[test]
    fn probe_token_mode_desktop_json_and_non_object_rejection() {
        let (l, base) = bind();
        let h = std::thread::spawn(move || {
            ok(&l, "GET /api/status ", json!({"auth_required": false}));
            ok(&l, "GET /api/status ", json!(null));
        });
        let tr = probe_remote_auth(&base, &[]);
        assert_eq!(
            tr.to_desktop_json(),
            json!({"baseUrl": base, "reachable": true, "authMode": "token", "providers": [], "version": null, "error": null})
        );
        assert!(!tr.supports_native_pkce());
        let br = probe_remote_auth(&base, &[]);
        assert!(
            !br.reachable
                && br.auth_mode == DetectedAuth::Unknown
                && br.to_desktop_json()["authMode"] == "unknown"
        );
        h.join().unwrap();
    }

    #[test]
    fn probe_and_test_bound_responses_strip_headers_and_redact_unparseable_url() {
        let raw = format!("https://{}:{}@bad host/?token=sample", "u", "p");
        let bad = probe_remote_auth(&raw, &[]);
        assert!(!bad.reachable && bad.base_url.is_empty());
        for opaque in [
            "token:opaque-sample",
            "data:text/plain,opaque-sample",
            "mailto:alice@example.test",
            "file:///etc/passwd",
            "ftp://example.test/x",
            "https://example.test\n/hermes",
            "https://example.test/\x07",
        ] {
            let res = probe_remote_auth(opaque, &[]);
            assert!(
                !res.reachable && res.base_url.is_empty(),
                "leaked {opaque:?}"
            );
        }
        let with_creds = probe_remote_auth(
            &format!("https://{}:{}@example.test/p?token=x#f", "u", "p"),
            &[],
        );
        assert_eq!(with_creds.base_url, "https://example.test/p");
        let (l, base) = bind();
        let h = std::thread::spawn(move || {
            let st = json!({"auth_required": false});
            let lo = serve_status(&l, "GET /api/status ", "200 OK", st).to_ascii_lowercase();
            assert!(!lo.contains("authorization:") && !lo.contains("cookie:"));
            assert!(!lo.contains("spoof.test") && lo.contains("x-ok: 1\r\n"));
            let mut s = crate::tests::accept_request(&l);
            let (mut r, mut hdr) = (BufReader::new(&mut s), String::new());
            while !hdr.ends_with("\r\n\r\n") && r.read_line(&mut hdr).unwrap_or(0) > 0 {}
            let big = "HTTP/1.1 200 OK\r\nContent-Length: 99999999\r\nConnection: close\r\n\r\n";
            let _ = s.write_all(big.as_bytes());
            ok(&l, "GET /api/status ", json!(null));
            ok(&l, "GET /api/status ", json!({"auth_required": true}));
            ok(&l, "POST /api/auth/ws-ticket ", json!({"ticket": ""}));
            ok(&l, "GET /api/status ", json!({"auth_required": false}));
            ok(&l, "GET /api/auth/me ", json!("html"));
        });
        let hdrs = vec![
            ("Authorization".into(), "Bearer leak".into()),
            ("Cookie".into(), "sid=leak".into()),
            ("Host".into(), "spoof.test".into()),
            ("X-Ok".into(), "1".into()),
        ];
        assert!(probe_remote_auth(&base, &hdrs).reachable);
        assert!(!probe_remote_auth(&base, &[]).reachable);
        assert!(test_remote_connection(&base, false, "t", &[]).is_err());
        assert!(test_remote_connection(&base, true, "t", &[]).is_err());
        assert!(test_remote_connection(&base, false, "t", &[]).is_err());
        h.join().unwrap();
    }
}
