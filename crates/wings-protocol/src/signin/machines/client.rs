use super::{
    Account, B64, CLIENT_ID, Failure, Handoff, Operation, Result, Snapshot, Source, State, Team,
    checked_token, gateway_base, parse, rows, text,
};
use crate::api::Connection;
use base64::Engine;
use reqwest::blocking::{Client, RequestBuilder};
use serde_json::{Value, json};
use std::{
    io::Read,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use url::Url;

// Only an already attached local install may be the Machines bridge. A
// remote gateway can identify its viewer, not confer desktop Cloud consent.
/// Adapter for an already running, validated local session-authority-v1
/// descriptor (default profile, authHost, passive). Not a remote Connection.
/// Mint a fresh one-use HTTP ticket on the blocking worker for this exact route.
pub trait LocalInstall: Send + Sync {
    fn api_origin(&self) -> &str;
    fn ticket(
        &self,
        method: &str,
        url: &str,
        body: Option<&Value>,
    ) -> std::result::Result<String, Failure>;
}
pub(super) enum Auth {
    Viewer { token: String, oauth: bool },
    Install(Arc<dyn LocalInstall>),
}
pub(super) struct Gateway {
    pub(super) url: String,
    pub(super) auth: Auth,
}
fn checked_agent_id(id: &str) -> Result<&str> {
    if !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        Ok(id)
    } else {
        Err(Failure::Invalid)
    }
}
fn account_query(account_id: Option<&str>) -> String {
    account_id
        .filter(|a| !a.is_empty())
        .map(|a| {
            let enc: String = url::form_urlencoded::byte_serialize(a.as_bytes()).collect();
            format!("?account={}", enc.replace('+', "%20"))
        })
        .unwrap_or_default()
}
fn is_graphic_token(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_graphic())
}
fn sensitive_header(value: &str) -> Result<reqwest::header::HeaderValue> {
    let mut hv = reqwest::header::HeaderValue::from_str(value).map_err(|_| Failure::Invalid)?;
    hv.set_sensitive(true);
    Ok(hv)
}
impl Gateway {
    pub(super) fn from_connection(c: &Connection) -> Result<Self> {
        if c.token.is_empty() {
            return Err(Failure::SignIn(Handoff::Gateway));
        }
        if !is_graphic_token(&c.token) {
            return Err(Failure::Invalid);
        }
        let raw = c.url.trim();
        if raw.contains('\\') || raw.chars().any(char::is_control) {
            return Err(Failure::Invalid);
        }
        let mut u = Url::parse(raw).map_err(|_| Failure::Invalid)?;
        match u.scheme() {
            "wss" => u.set_scheme("https").map_err(|_| Failure::Invalid)?,
            "ws" => u.set_scheme("http").map_err(|_| Failure::Invalid)?,
            _ => (),
        }
        let host = u.host_str().ok_or(Failure::Invalid)?.trim_end_matches('.');
        if host == "portal.nousresearch.com" {
            return Err(Failure::Invalid);
        }
        let base = gateway_base(u.as_str(), true).ok_or(Failure::Invalid)?;
        Ok(Self {
            url: base.strip_suffix("/api/ws").unwrap_or(&base).to_owned(),
            auth: Auth::Viewer {
                token: c.token.clone(),
                oauth: c.oauth,
            },
        })
    }
    pub(super) fn send(&self, client: &Client, op: &Operation) -> Result<Value> {
        let req = match (&self.auth, op) {
            (Auth::Viewer { token, oauth }, Operation::Viewer) => {
                let extra = crate::credentials::runtime_headers(&self.url);
                let req = crate::signin::with_runtime_headers(
                    client.get(format!("{}/api/auth/me", self.url)),
                    &extra,
                    false,
                );
                if *oauth {
                    req.bearer_auth(token)
                } else {
                    req.header("X-Hermes-Session-Token", sensitive_header(token)?)
                }
            }
            (
                Auth::Install(install),
                Operation::Snapshot
                | Operation::Refresh(_)
                | Operation::Start { .. }
                | Operation::Connect { .. },
            ) => {
                let (method, path, body) = match op {
                    Operation::Refresh(id) => (
                        "POST",
                        "/api/cloud/machines/refresh".to_owned(),
                        Some(id.as_ref().map_or(json!({}), |id| json!({"accountId":id}))),
                    ),
                    Operation::Start {
                        account_id,
                        machine_id,
                    } => {
                        let id = checked_agent_id(machine_id)?;
                        let q = account_query(account_id.as_deref());
                        (
                            "POST",
                            format!("/api/cloud/agents/{id}/start{q}"),
                            Some(json!({})),
                        )
                    }
                    Operation::Connect {
                        account_id,
                        machine_id,
                    } => {
                        let id = checked_agent_id(machine_id)?;
                        let q = account_query(account_id.as_deref());
                        (
                            "POST",
                            format!("/api/cloud/agents/{id}/connect{q}"),
                            Some(json!({})),
                        )
                    }
                    _ => ("GET", "/api/cloud/machines".to_owned(), None),
                };
                if install.api_origin() != self.url {
                    return Err(Failure::Invalid);
                }
                let url = format!("{}{path}", self.url);
                let ticket = install.ticket(method, &url, body.as_ref())?;
                if !is_graphic_token(&ticket) {
                    return Err(Failure::Denied);
                }
                let req = match body {
                    Some(body) => client
                        .post(url)
                        .json(&body)
                        .timeout(Duration::from_secs(30)),
                    None => client.get(url),
                };
                req.header("X-Hermes-Gateway-Ticket", sensitive_header(&ticket)?)
            }
            _ => return Err(Failure::Invalid),
        };
        let (status, body) = request(req)?;
        let code = body["detail"]["code"]
            .as_str()
            .or_else(|| body["error"].as_str());
        match (status, code) {
            (200..=299, _) => Ok(body),
            (
                _,
                Some(
                    "cloud_scope_required"
                    | "insufficient_scope"
                    | "portal_signin_required"
                    | "org_selection_required",
                ),
            ) if !matches!(op, Operation::Viewer) => Err(Failure::SignIn(Handoff::InstallNous)),
            (401, _) => Err(Failure::SignIn(Handoff::Gateway)),
            (403, _) => Err(Failure::Denied),
            (404, None) => Err(Failure::RouteMissing),
            _ => Err(Failure::Unavailable),
        }
    }
}
pub(super) fn request(req: RequestBuilder) -> Result<(u16, Value)> {
    let response = req.send().map_err(|_| Failure::Unavailable)?;
    read_response(response)
}
pub(super) fn read_response(response: reqwest::blocking::Response) -> Result<(u16, Value)> {
    const LIMIT: u64 = 2 * 1024 * 1024;
    let status = response.status().as_u16();
    let mut bytes = vec![];
    response
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Failure::Unavailable)?;
    if bytes.len() as u64 > LIMIT {
        return Err(Failure::Invalid);
    }
    match serde_json::from_slice(&bytes) {
        Ok(v) => Ok((status, v)),
        Err(_) if !(200..=299).contains(&status) => Ok((status, Value::Null)),
        _ => Err(Failure::Invalid),
    }
}
pub(super) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
pub(super) struct PortalSession {
    pub(super) backoff: Option<std::time::Instant>,
    pub(super) can_connect: bool,
    pub(super) access: String,
    pub(super) refresh: String,
    pub(super) expires: u64,
    pub(super) sub: Option<String>,
    pub(super) org: Option<String>,
    pub(super) label: Option<String>,
}
pub(super) const CONSENT: Failure = Failure::SignIn(Handoff::PortalBrowser);
pub(super) fn active(stop: &AtomicBool) -> Result<()> {
    if stop.load(Ordering::Acquire) {
        Err(Failure::Cancelled)
    } else {
        Ok(())
    }
}
impl PortalSession {
    pub(super) fn new(body: &Value) -> Result<Self> {
        let access = checked_token(body, "Portal").map_err(|_| Failure::Invalid)?;
        let refresh = text(&body["refresh_token"])
            .filter(|s| is_graphic_token(s))
            .ok_or(Failure::Invalid)?;
        if let Some(scopes) = body["scope"].as_str()
            && !scopes.split_whitespace().any(|s| s == "agents:read")
        {
            return Err(CONSENT);
        }
        // Display hints only. The Portal, not local JWT parsing, authorizes every list.
        let claims: Value = access
            .split('.')
            .nth(1)
            .and_then(|s| B64.decode(s).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(Value::Null);
        let expires = body["expires_in"]
            .as_u64()
            .filter(|s| *s > 0)
            .map(|s| now().saturating_add(s))
            .or_else(|| claims["exp"].as_u64())
            .unwrap_or_else(|| now() + 300);
        let can_connect = body["scope"]
            .as_str()
            .is_none_or(|scope| scope.split_whitespace().any(|s| s == "agents:connect"));
        Ok(Self {
            backoff: None,
            can_connect,
            access,
            refresh,
            expires,
            sub: text(&claims["sub"]),
            org: text(&claims["org_id"]),
            label: text(&claims["email"]).or_else(|| text(&claims["name"])),
        })
    }
    pub(super) fn rotate(&mut self, http: &Client, base: &str, stop: &AtomicBool) -> Result<()> {
        active(stop)?;
        let grant = json!({
            "client_id":CLIENT_ID,
            "grant_type":"refresh_token",
            "refresh_token":self.refresh,
        });
        let (status, v) = request(http.post(format!("{base}/api/oauth/token")).json(&grant))?;
        match (status, v["error"].as_str()) {
            (401, _) | (400, Some("invalid_grant" | "unauthorized_client")) => return Err(CONSENT),
            (200, _) => (),
            _ => return Err(Failure::Unavailable),
        }
        let next = Self::new(&v).map_err(|_| CONSENT)?;
        if self.sub != next.sub || self.org != next.org {
            return Err(CONSENT);
        }
        *self = next;
        Ok(())
    }
    pub(super) fn start_machine(
        &mut self,
        http: &Client,
        base: &str,
        machine_id: &str,
        stop: &AtomicBool,
        current: Option<&str>,
    ) -> Result<Snapshot> {
        let id = checked_agent_id(machine_id)?;
        if self.expires <= now() + 60 {
            self.rotate(http, base, stop)?;
        }
        active(stop)?;
        let (status, _) = request(
            http.post(format!("{base}/api/agents/{id}/start"))
                .bearer_auth(&self.access)
                .json(&json!({})),
        )?;
        match status {
            200..=299 => (),
            401 | 403 => return Err(CONSENT),
            _ => return Err(Failure::Unavailable),
        }
        self.list(http, base, stop, current)
    }
    pub(super) fn list(
        &mut self,
        http: &Client,
        base: &str,
        stop: &AtomicBool,
        current: Option<&str>,
    ) -> Result<Snapshot> {
        if self.expires <= now() + 60 {
            self.rotate(http, base, stop)?;
        }
        let get = |token: &str| {
            active(stop)?;
            request(http.get(format!("{base}/api/agents")).bearer_auth(token))
        };
        let (mut status, mut v) = get(&self.access)?;
        if status == 401 {
            let rejected = self.access.clone();
            self.rotate(http, base, stop)?;
            if self.access == rejected {
                return Err(CONSENT);
            }
            (status, v) = get(&self.access)?;
        }
        match status {
            200 => (),
            401 | 403 => return Err(CONSENT),
            409 if v["error"] == "org_selection_required" => return Err(CONSENT),
            _ => return Err(Failure::Unavailable),
        }
        self.decode_listing(v, current)
    }
    pub(super) fn decode_listing(&self, mut v: Value, current: Option<&str>) -> Result<Snapshot> {
        let mut org: Option<Team> = parse(v["org"].clone())?;
        if let Some(id) = &self.org {
            if org.as_ref().is_some_and(|o| o.id != *id) {
                return Err(CONSENT);
            }
            org.get_or_insert_with(|| Team {
                id: id.clone(),
                name: id.clone(),
                slug: None,
                is_personal: false,
                role: "MEMBER".into(),
            });
        }
        let id = self
            .sub
            .as_ref()
            .zip(org.as_ref())
            .map(|(s, o)| format!("{s}:{}", o.id));
        let machines = rows(
            v.get_mut("agents").ok_or(Failure::Invalid)?.take(),
            id.as_deref(),
            None,
            current,
            true,
        )?;
        let account = Account {
            source: Source::Portal,
            id,
            user_id: self.sub.clone(),
            label: self.label.clone(),
            org,
            can_connect: self.can_connect,
            can_create: false,
            listed_at: Some(now() * 1000),
            state: State::Ready,
            machines,
            error_code: (!self.can_connect).then(|| "cloud_scope_required".into()),
        };
        Ok(Snapshot {
            accounts: vec![account],
            self_machine_id: None,
            can_disconnect: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials::{StoredRecord, clear_runtime_record, sync_runtime_record};
    use crate::signin::protocol::serve;
    use std::{net::TcpListener, thread};

    #[test]
    fn viewer_request_attaches_filtered_runtime_headers() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        sync_runtime_record(
            &base,
            &StoredRecord {
                headers: vec![
                    ("CF-Access-Client-Id".into(), "cid-viewer".into()),
                    ("Authorization".into(), format!("{} stale-v", "Bearer")),
                    ("Cookie".into(), "sid=spoof".into()),
                    ("X-Hermes-Session-Token".into(), "stale-sess".into()),
                    ("X-Hermes-Gateway-Ticket".into(), "stale-tkt".into()),
                    ("Sec-Fetch-Site".into(), "same-origin".into()),
                ],
                ..Default::default()
            },
        );
        let srv = thread::spawn(move || {
            for expected_auth in [
                format!("{}: {} {}", "authorization", "bearer", "live-oauth"),
                "x-hermes-session-token: live-sess".to_owned(),
            ] {
                serve(
                    &listener,
                    "GET /api/auth/me ",
                    |headers, _| {
                        let lo = headers.to_ascii_lowercase();
                        assert!(lo.lines().any(|l| l == "cf-access-client-id: cid-viewer"));
                        assert!(lo.lines().any(|l| l == expected_auth), "{headers}");
                        assert!(!lo.lines().any(|l| l.starts_with("cookie:")));
                        assert!(
                            !lo.lines()
                                .any(|l| l.starts_with("x-hermes-gateway-ticket:"))
                        );
                        assert!(!lo.lines().any(|l| l.starts_with("sec-fetch-site:")));
                    },
                    json!({"provider": "nous", "user_id": "u-viewer"}),
                );
            }
        });
        let http = Client::builder().no_proxy().build().unwrap();
        for (oauth, token) in [(true, "live-oauth"), (false, "live-sess")] {
            let gw = Gateway::from_connection(&Connection {
                url: format!("{base}/api/ws"),
                oauth,
                token: token.into(),
                ..Default::default()
            })
            .unwrap();
            let v = gw.send(&http, &Operation::Viewer).unwrap();
            assert_eq!(v["user_id"], "u-viewer");
        }
        clear_runtime_record(&base);
        srv.join().unwrap();
    }
}
