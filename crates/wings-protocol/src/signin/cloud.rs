//! The desktop's own Hermes Cloud session (public client `hermes-desktop`):
//! browser sign-in, token refresh, machine discovery, and the per-machine
//! bearer exchange (RFC 8693).
//!
//! Tokens live only in the injected [`CloudVault`] (the OS keychain in the
//! app). No method returns the portal token, and no error carries a token, a
//! server body or a URL. The team is chosen in the browser during sign-in: the
//! portal pins it into the token.

use super::{B64, CLIENT_ID, PORTAL, REQUEST_TIMEOUT, authorize, checked_token, gateway_base};
use crate::credentials::{NativeTokenSet, now_unix_secs};
use base64::Engine;
use reqwest::blocking::{Client, RequestBuilder};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::Read,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

mod registry;
pub use registry::{Binding, Registry};

/// Provider marker on the stored portal session.
pub const PORTAL_PROVIDER: &str = "hermes-desktop";
/// Provider marker on a machine bearer minted by the exchange.
pub const AGENT_PROVIDER: &str = "hermes-cloud-agent";
const TOKEN_TYPE: &str = "urn:ietf:params:oauth:token-type:access_token";
const EXCHANGE_GRANT: &str = "urn:ietf:params:oauth:grant-type:token-exchange";
const MAX_BODY: u64 = 2 * 1024 * 1024;
const BINDING_MAX_AGE_MS: u64 = 5 * 60_000;
const REDISCOVERY_MIN: Duration = Duration::from_secs(60);

/// Why a Hermes Cloud call failed. Carries no server text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloudError {
    NotSignedIn,
    SessionExpired,
    SignedOutWhileConnecting,
    AccessLost,
    AgentNotFound,
    InsecureUrl,
    RateLimited(u64),
    Unavailable,
    SignInFailed,
    Storage,
}
type Res<T> = Result<T, CloudError>;

/// Where the session is kept. The app backs this with its keychain store.
pub trait CloudVault: Send + Sync {
    fn load(&self, url: &str) -> Option<NativeTokenSet>;
    fn store(&self, url: &str, tokens: NativeTokenSet) -> Result<(), String>;
    fn clear(&self, url: &str);
    /// Non-secret machine bindings, as JSON text.
    fn load_registry(&self) -> Option<String>;
    fn store_registry(&self, text: &str);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoginOutcome {
    pub signed_in: bool,
    pub cancelled: bool,
}

struct Flow {
    stop: Arc<AtomicBool>,
    url: Option<String>,
}
#[derive(Default)]
struct State {
    flow: Option<Flow>,
    /// Bumped by every sign-in and sign-out; work that began earlier stores nothing.
    generation: u64,
    exchange_not_before: Option<Instant>,
    last_discovery: Option<Instant>,
    discovery_seq: u64,
    reconciled_seq: u64,
}

pub struct CloudSession {
    portal: String,
    vault: Box<dyn CloudVault>,
    state: Mutex<State>,
    registry: Mutex<Option<Registry>>,
    refresh: Mutex<()>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
fn now_ms() -> u64 {
    u64::try_from(now_unix_secs()).unwrap_or(0) * 1000
}
fn claims(token: &str) -> Value {
    let body = token.split('.').nth(1).and_then(|s| B64.decode(s).ok());
    body.and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null)
}
/// Who the token belongs to (person and team). Compared, never trusted.
fn principal(token: &str) -> Option<String> {
    let c = claims(token);
    let org = c["org_id"].as_str().unwrap_or("");
    match c["sub"].as_str().filter(|s| !s.is_empty()) {
        Some(sub) => Some(format!("{sub}|{org}")),
        None => (!org.is_empty()).then(|| org.to_owned()),
    }
}
fn token_set(body: &Value, provider: &str, user: &str) -> Option<NativeTokenSet> {
    let access_token = checked_token(body, "Portal").ok()?;
    let secs = body["expires_in"].as_i64().filter(|s| *s > 0);
    let expires_at = secs
        .map(|s| now_unix_secs().saturating_add(s))
        .or_else(|| claims(&access_token)["exp"].as_i64().filter(|e| *e > 0))
        .unwrap_or_else(|| now_unix_secs() + 300);
    let refresh = body["refresh_token"].as_str().unwrap_or("");
    let graphic = refresh.bytes().all(|b| b.is_ascii_graphic());
    Some(NativeTokenSet {
        access_token,
        refresh_token: if graphic { refresh } else { "" }.to_owned(),
        expires_at,
        provider: provider.to_owned(),
        user_id: user.to_owned(),
        ..Default::default()
    })
}
fn portal_tokens(body: &Value) -> Option<NativeTokenSet> {
    let scopes = body["scope"].as_str();
    if scopes.is_some_and(|s| !s.split_whitespace().any(|x| x == "agents:read")) {
        return None;
    }
    token_set(body, PORTAL_PROVIDER, "").filter(|t| !t.refresh_token.is_empty())
}
fn retry_after(raw: Option<&str>) -> u64 {
    raw.and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(60)
        .clamp(1, 900)
}
fn request(req: RequestBuilder) -> Res<(u16, u64, Value)> {
    let resp = req.send().map_err(|_| CloudError::Unavailable)?;
    let status = resp.status().as_u16();
    let hdr = resp.headers().get(reqwest::header::RETRY_AFTER);
    let wait = retry_after(hdr.and_then(|v| v.to_str().ok()));
    let mut raw = Vec::new();
    let read = resp.take(MAX_BODY + 1).read_to_end(&mut raw);
    if read.is_err() || raw.len() as u64 > MAX_BODY {
        return Err(CloudError::Unavailable);
    }
    let body = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    Ok((status, wait, body))
}
fn http(base: &str) -> Res<Client> {
    let b = crate::http_proxy::pin_localhost_loopback_blocking(Client::builder())
        .redirect(reqwest::redirect::Policy::none())
        .timeout(REQUEST_TIMEOUT);
    let b = if base.starts_with("http://") {
        b.no_proxy()
    } else {
        b
    };
    b.build().map_err(|_| CloudError::Unavailable)
}
/// The machine fields the page may see.
fn trim_agent(a: &Value) -> Option<Value> {
    let id = a["id"].as_str()?;
    let text = |k: &str, d: &str| a[k].as_str().unwrap_or(d).to_owned();
    Some(
        json!({ "id": id, "name": text("name", id), "status": text("status", "unknown"),
        "dashboardUrl": a["dashboardUrl"].as_str(),
        "dashboardGatewayState": text("dashboardGatewayState", "unknown") }),
    )
}
fn trim_org(o: &Value) -> Option<Value> {
    let id = o["id"].as_str()?;
    Some(
        json!({ "id": id, "slug": o["slug"].as_str(), "name": o["name"].as_str().unwrap_or(id),
        "isPersonal": o["isPersonal"].as_bool().unwrap_or(false),
        "role": o["role"].as_str().unwrap_or("MEMBER") }),
    )
}

impl CloudSession {
    pub fn new(vault: Box<dyn CloudVault>) -> Self {
        Self::with_portal(PORTAL, vault)
    }
    /// A session against another portal base, for tests on loopback.
    pub fn with_portal(portal: &str, vault: Box<dyn CloudVault>) -> Self {
        Self {
            portal: portal.trim_end_matches('/').to_owned(),
            vault,
            state: Mutex::default(),
            registry: Mutex::default(),
            refresh: Mutex::default(),
        }
    }
    pub fn portal_base_url(&self) -> &str {
        &self.portal
    }
    pub fn signed_in(&self) -> bool {
        self.vault.load(&self.portal).is_some_and(|t| {
            !t.refresh_token.is_empty()
                || (!t.access_token.is_empty() && t.expires_at > now_unix_secs())
        })
    }
    fn generation(&self) -> u64 {
        lock(&self.state).generation
    }
    pub fn pending_login_url(&self) -> Option<String> {
        lock(&self.state).flow.as_ref().and_then(|f| f.url.clone())
    }
    /// Stops the pending browser sign-in. `false` when none is pending.
    pub fn cancel_login(&self) -> bool {
        let guard = lock(&self.state);
        let flow = guard.flow.as_ref();
        flow.is_some_and(|f| !f.stop.swap(true, Ordering::AcqRel))
    }
    /// Blocks until the browser returns, the user cancels, or five minutes pass.
    /// A cancel keeps an existing session. Starting again ends the older attempt.
    pub fn login(&self, open: impl FnOnce(&str) -> Result<(), String>) -> Res<LoginOutcome> {
        let stop = Arc::new(AtomicBool::new(false));
        let generation = {
            let mut st = lock(&self.state);
            let flow = Flow {
                stop: stop.clone(),
                url: None,
            };
            if let Some(old) = st.flow.replace(flow) {
                old.stop.store(true, Ordering::Release);
            }
            st.generation
        };
        let mine = |f: &Flow| Arc::ptr_eq(&f.stop, &stop);
        let capture = |url: &str| {
            if let Some(f) = lock(&self.state).flow.as_mut().filter(|f| mine(f)) {
                f.url = Some(url.to_owned());
            }
            open(url)
        };
        let denied = AtomicBool::new(false);
        let got = authorize("", &self.portal, false, &stop, capture, |_, _, _, body| {
            portal_tokens(&body).ok_or_else(|| "Portal token response refused.".into())
        });
        if let Err(e) = &got {
            denied.store(super::is_cancel(e), Ordering::Release);
        }
        // Commit under the state lock: a sign-out or cancel cannot slip between.
        let mut st = lock(&self.state);
        let current = st.generation == generation && st.flow.as_ref().is_some_and(mine);
        if st.flow.as_ref().is_some_and(mine) {
            st.flow = None;
        }
        if stop.load(Ordering::Acquire) || denied.load(Ordering::Acquire) || !current {
            drop(st);
            return Ok(LoginOutcome {
                signed_in: self.signed_in(),
                cancelled: true,
            });
        }
        let tokens = got.map_err(|_| CloudError::SignInFailed)?;
        let who = principal(&tokens.access_token);
        self.vault
            .store(&self.portal, tokens)
            .map_err(|_| CloudError::Storage)?;
        st.generation += 1;
        drop(st);
        self.adopt(who);
        Ok(LoginOutcome {
            signed_in: true,
            cancelled: false,
        })
    }
    /// Signing in as another person or team drops the previous one's machines.
    fn adopt(&self, who: Option<String>) {
        let old = self.with_registry(|r| (r.owner.clone(), r.urls()));
        if old.0 != who {
            for url in &old.1 {
                self.vault.clear(url);
            }
            self.edit_registry(|r| {
                r.agents.clear();
                r.owner = who;
            });
        }
    }
    /// Clears the session and every machine bearer it minted; returns their URLs.
    /// The bindings stay, so saved machines reconnect after the next sign-in.
    pub fn logout(&self) -> Vec<String> {
        let mut st = lock(&self.state);
        st.generation += 1;
        if let Some(flow) = st.flow.take() {
            flow.stop.store(true, Ordering::Release);
        }
        self.vault.clear(&self.portal);
        let urls = self.with_registry(Registry::urls);
        for url in &urls {
            self.vault.clear(url);
        }
        urls
    }
    /// The portal token, refreshed when near expiry or when `rejected` is still
    /// the stored one. One refresh at a time; a rejected refresh signs out.
    fn access_token(&self, client: &Client, rejected: Option<&str>) -> Res<String> {
        let _flight = lock(&self.refresh);
        let generation = self.generation();
        let held = self
            .vault
            .load(&self.portal)
            .ok_or(CloudError::NotSignedIn)?;
        let refused = rejected == Some(held.access_token.as_str());
        if !refused && !held.needs_refresh(now_unix_secs()) {
            return Ok(held.access_token);
        }
        let grant = json!({ "grant_type": "refresh_token", "client_id": CLIENT_ID,
            "refresh_token": held.refresh_token });
        let url = format!("{}/api/oauth/token", self.portal);
        let (status, _, body) = request(client.post(url).json(&grant))?;
        let dead = matches!(
            body["error"].as_str(),
            Some("invalid_grant" | "unauthorized_client")
        );
        let st = lock(&self.state);
        if st.generation != generation {
            return Err(CloudError::NotSignedIn);
        }
        if status == 401 || (status == 400 && dead) {
            self.vault.clear(&self.portal);
            return Err(CloudError::SessionExpired);
        }
        if status != 200 {
            return Err(CloudError::Unavailable);
        }
        let next = portal_tokens(&body).ok_or(CloudError::Unavailable)?;
        let access = next.access_token.clone();
        self.vault
            .store(&self.portal, next)
            .map_err(|_| CloudError::Storage)?;
        Ok(access)
    }
    /// The machines of the signed-in team, trimmed to what the page shows.
    pub fn discover(&self) -> Res<Value> {
        let client = http(&self.portal)?;
        let (seq, generation) = {
            let mut st = lock(&self.state);
            st.discovery_seq += 1;
            st.last_discovery = Some(Instant::now());
            (st.discovery_seq, st.generation)
        };
        let started = now_ms();
        let url = format!("{}/api/agents", self.portal);
        let list = |token: &str| request(client.get(&url).bearer_auth(token));
        let mut token = self.access_token(&client, None)?;
        let (mut status, _, mut body) = list(&token)?;
        if status == 401 {
            token = self.access_token(&client, Some(&token))?;
            (status, _, body) = list(&token)?;
        }
        match status {
            200 => {}
            401 => return Err(CloudError::SessionExpired),
            _ => return Err(CloudError::Unavailable),
        }
        let rows = body["agents"].as_array().ok_or(CloudError::Unavailable)?;
        let agents: Vec<Value> = rows.iter().filter_map(trim_agent).collect();
        self.reconcile(&agents, seq, generation, started)?;
        let org = trim_org(&body["org"]).or_else(|| {
            let id = claims(&token)["org_id"].clone();
            trim_org(&json!({ "id": id }))
        });
        Ok(json!({ "agents": agents, "org": org }))
    }
    /// Makes the bindings exactly what the portal lists. Two machines sharing a
    /// URL bind neither; a URL that lost its machine loses its bearer.
    fn reconcile(&self, agents: &[Value], seq: u64, generation: u64, at: u64) -> Res<()> {
        let mut by_url: BTreeMap<String, Option<String>> = BTreeMap::new();
        for a in agents {
            let (id, url) = (a["id"].as_str(), a["dashboardUrl"].as_str());
            if let (Some(id), Some(url)) = (id, url.and_then(|u| gateway_base(u, true))) {
                by_url
                    .entry(url)
                    .and_modify(|v| *v = None)
                    .or_insert_with(|| Some(id.to_owned()));
            }
        }
        let bound = by_url.into_iter().filter_map(|(url, id)| {
            let agent_id = id?;
            Some((
                url,
                Binding {
                    agent_id,
                    confirmed_at: at,
                },
            ))
        });
        let next: BTreeMap<_, _> = bound.collect();
        let mut st = lock(&self.state);
        if st.generation != generation {
            return Err(CloudError::SignedOutWhileConnecting);
        }
        if seq < st.reconciled_seq {
            return Ok(());
        }
        st.reconciled_seq = seq;
        let old = self.with_registry(|r| r.agents.clone());
        for (url, was) in &old {
            if next.get(url).is_none_or(|n| n.agent_id != was.agent_id) {
                self.vault.clear(url);
            }
        }
        self.edit_registry(|r| r.agents = next);
        Ok(())
    }
    fn fresh_agent(&self, base: &str) -> Option<String> {
        let b = self.with_registry(|r| r.agents.get(base).cloned())?;
        let age = now_ms().checked_sub(b.confirmed_at)?;
        (b.confirmed_at > 0 && age < BINDING_MAX_AGE_MS).then_some(b.agent_id)
    }
    /// Signs in to one machine and stores its bearer. Only a machine the portal
    /// listed within five minutes qualifies; `hint` can force a new listing but
    /// never picks the machine. Returns the normalized URL.
    pub fn agent_sign_in(&self, dashboard_url: &str, hint: Option<&str>) -> Res<String> {
        let base = gateway_base(dashboard_url, true).ok_or(CloudError::InsecureUrl)?;
        if self.vault.load(&self.portal).is_none() {
            return Err(CloudError::NotSignedIn);
        }
        let mut id = self.fresh_agent(&base);
        if id.is_none() || hint.is_some_and(|h| id.as_deref() != Some(h)) {
            self.discover()?;
            id = self.fresh_agent(&base);
        }
        let id = id.ok_or(CloudError::AgentNotFound)?;
        self.exchange_into(&base, &id)?;
        Ok(base)
    }
    /// Renews the bearer of a known Cloud machine. `None`: not a Cloud machine.
    /// Background callers list the portal's machines at most once a minute.
    pub fn renew(&self, base: &str) -> Option<Res<NativeTokenSet>> {
        self.with_registry(|r| r.agents.contains_key(base).then_some(()))?;
        Some((|| {
            if self.fresh_agent(base).is_none() {
                let last = lock(&self.state).last_discovery;
                if last.is_some_and(|t| t.elapsed() < REDISCOVERY_MIN) {
                    return Err(CloudError::Unavailable);
                }
                self.discover()?;
            }
            let id = self.fresh_agent(base).ok_or(CloudError::AgentNotFound)?;
            self.exchange_into(base, &id)
        })())
    }
    fn exchange_into(&self, base: &str, agent_id: &str) -> Res<NativeTokenSet> {
        let generation = self.generation();
        let tokens = self.exchange(agent_id)?;
        let st = lock(&self.state);
        if st.generation != generation {
            return Err(CloudError::SignedOutWhileConnecting);
        }
        let bound = self.with_registry(|r| r.agents.get(base).map(|b| b.agent_id.clone()));
        if bound.as_deref() != Some(agent_id) {
            return Err(CloudError::AgentNotFound);
        }
        self.vault
            .store(base, tokens.clone())
            .map_err(|_| CloudError::Storage)?;
        Ok(tokens)
    }
    /// One exchange, plus one retry after a forced refresh. A 429 stops every
    /// exchange until the portal's wait is over.
    fn exchange(&self, agent_id: &str) -> Res<NativeTokenSet> {
        if let Some(until) = lock(&self.state).exchange_not_before {
            let left = until.saturating_duration_since(Instant::now());
            if !left.is_zero() {
                return Err(CloudError::RateLimited(left.as_secs() + 1));
            }
        }
        let client = http(&self.portal)?;
        let url = format!("{}/api/oauth/token", self.portal);
        let mut subject = self.access_token(&client, None)?;
        for attempt in 0..2 {
            let grant = json!({ "grant_type": EXCHANGE_GRANT, "client_id": CLIENT_ID,
                "subject_token": subject, "subject_token_type": TOKEN_TYPE,
                "audience": format!("agent:{agent_id}") });
            let (status, wait, body) = request(client.post(&url).json(&grant))?;
            let code = body["error"].as_str();
            if status == 200 {
                let set = token_set(&body, AGENT_PROVIDER, agent_id);
                return set.ok_or(CloudError::Unavailable);
            }
            if status == 429 || code == Some("slow_down") {
                let until = Instant::now() + Duration::from_secs(wait);
                lock(&self.state).exchange_not_before = Some(until);
                return Err(CloudError::RateLimited(wait));
            }
            let stale = status == 401 || code == Some("invalid_grant");
            if stale && attempt == 0 {
                let next = self.access_token(&client, Some(&subject))?;
                if next != subject {
                    subject = next;
                    continue;
                }
            }
            if stale || matches!(code, Some("invalid_target" | "unauthorized_client")) {
                return Err(CloudError::AccessLost);
            }
            return Err(CloudError::Unavailable);
        }
        Err(CloudError::AccessLost)
    }
    fn with_registry<R>(&self, f: impl FnOnce(&Registry) -> R) -> R {
        let mut slot = lock(&self.registry);
        f(slot.get_or_insert_with(|| {
            let text = self.vault.load_registry();
            text.map(|t| Registry::parse(&t)).unwrap_or_default()
        }))
    }
    fn edit_registry(&self, f: impl FnOnce(&mut Registry)) {
        self.with_registry(|_| ());
        let mut slot = lock(&self.registry);
        if let Some(r) = slot.as_mut() {
            f(r);
            self.vault.store_registry(&r.to_text());
        }
    }
}

#[cfg(test)]
#[path = "cloud_tests.rs"]
mod tests;
