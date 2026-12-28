//! Fake portal on loopback and an in-memory vault. No real account or keychain.
use super::*;
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    sync::mpsc,
    thread,
};

struct Req {
    line: String,
    auth: String,
    body: Value,
}
type Answer = Box<dyn FnMut(&Req) -> (u16, &'static str, Value) + Send>;

fn read(s: &mut TcpStream) -> Option<Req> {
    let mut r = BufReader::new(s);
    let (mut line, mut auth, mut len) = (String::new(), String::new(), 0usize);
    r.read_line(&mut line).ok()?;
    loop {
        let mut h = String::new();
        r.read_line(&mut h).ok()?;
        let low = h.trim().to_ascii_lowercase();
        if low.is_empty() {
            break;
        }
        if let Some(v) = low.strip_prefix("content-length:") {
            len = v.trim().parse().ok()?;
        }
        if low.starts_with("authorization:") {
            auth = h.trim()["authorization:".len()..].trim().to_owned();
        }
    }
    let mut raw = vec![0; len];
    r.read_exact(&mut raw).ok()?;
    let body = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    Some(Req { line, auth, body })
}
/// Serves until the process ends; every request goes to `answer`.
fn portal(mut answer: Answer) -> String {
    let ln = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", ln.local_addr().unwrap());
    thread::spawn(move || {
        for s in ln.incoming() {
            let Ok(mut s) = s else { continue };
            let Some(req) = read(&mut s) else { continue };
            let (status, extra, body) = answer(&req);
            let text = body.to_string();
            let _ = write!(
                s,
                "HTTP/1.1 {status} X\r\n{extra}Connection: close\r\nContent-Length: {}\r\n\r\n{text}",
                text.len()
            );
        }
    });
    base
}

#[derive(Default)]
struct Shelf {
    tokens: HashMap<String, NativeTokenSet>,
    registry: Option<String>,
}
#[derive(Clone, Default)]
struct FakeVault(Arc<Mutex<Shelf>>);
impl CloudVault for FakeVault {
    fn load(&self, url: &str) -> Option<NativeTokenSet> {
        lock(&self.0).tokens.get(url).cloned()
    }
    fn store(&self, url: &str, tokens: NativeTokenSet) -> Result<(), String> {
        lock(&self.0).tokens.insert(url.into(), tokens);
        Ok(())
    }
    fn clear(&self, url: &str) {
        lock(&self.0).tokens.remove(url);
    }
    fn load_registry(&self) -> Option<String> {
        lock(&self.0).registry.clone()
    }
    fn store_registry(&self, text: &str) {
        lock(&self.0).registry = Some(text.into());
    }
}
impl FakeVault {
    fn token(&self, url: &str) -> Option<String> {
        self.load(url).map(|t| t.access_token)
    }
    fn seed(&self, base: &str, access: &str, expires_at: i64) {
        let set = NativeTokenSet {
            access_token: access.into(),
            refresh_token: "r-0".into(),
            expires_at,
            provider: PORTAL_PROVIDER.into(),
            ..Default::default()
        };
        self.store(base, set).unwrap();
    }
}

const LATER: i64 = 4_000_000_000;
const ONE: &str = "https://one.example.net";
const TWO: &str = "https://two.example.net";

fn jwt(sub: &str, org: &str) -> String {
    let c = B64.encode(json!({ "sub": sub, "org_id": org }).to_string());
    format!("h.{c}.s")
}
fn agents(rows: &[(&str, &str)]) -> Value {
    let list = rows.iter().map(|(id, url)| json!({ "id": id, "name": id, "status": "RUNNING", "dashboardUrl": url, "secretField": "sk-hidden" }));
    json!({ "agents": list.collect::<Vec<_>>(), "org": { "id": "o1", "name": "Team One" } })
}
/// The browser: follows the authorize URL's redirect with `query`.
fn browser(url: &str, query: &str) {
    let q: HashMap<String, String> = url::Url::parse(url)
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect();
    let to = url::Url::parse(&q["redirect_uri"]).unwrap();
    let host = format!("127.0.0.1:{}", to.port().unwrap());
    let line = format!(
        "GET /callback?{query}&state={} HTTP/1.1\r\nHost: {host}\r\n\r\n",
        q["state"]
    );
    thread::spawn(move || {
        let mut s = TcpStream::connect(host).unwrap();
        s.write_all(line.as_bytes()).unwrap();
        let _ = s.read_to_string(&mut String::new());
    });
}

#[test]
fn sign_in_list_and_connect_then_sign_out() {
    let access = jwt("u1", "o1");
    let expected = format!("Bearer {access}");
    let mint = access.clone();
    let base = portal(Box::new(move |r| {
        if r.line.starts_with("GET /api/agents ") {
            assert_eq!(r.auth, expected);
            return (
                200,
                "",
                agents(&[("a1", ONE), ("x", TWO), ("y", "https://two.example.net/")]),
            );
        }
        assert!(r.line.starts_with("POST /api/oauth/token "));
        assert!(r.auth.is_empty());
        if r.body["grant_type"] == "authorization_code" {
            return (
                200,
                "",
                json!({ "access_token": mint, "refresh_token": "r-1", "expires_in": 900 }),
            );
        }
        assert_eq!(r.body["audience"], "agent:a1");
        assert_eq!(r.body["subject_token"], json!(mint));
        (
            200,
            "",
            json!({ "access_token": "machine-1", "expires_in": 300 }),
        )
    }));
    let vault = FakeVault::default();
    let cloud = CloudSession::with_portal(&base, Box::new(vault.clone()));
    assert!(!cloud.signed_in());
    assert_eq!(cloud.discover(), Err(CloudError::NotSignedIn));
    assert_eq!(cloud.agent_sign_in(ONE, None), Err(CloudError::NotSignedIn));

    let out = cloud.login(|url| {
        assert_eq!(cloud.pending_login_url().as_deref(), Some(url));
        browser(url, "code=c-1");
        Ok(())
    });
    assert_eq!(
        out,
        Ok(LoginOutcome {
            signed_in: true,
            cancelled: false
        })
    );
    assert_eq!(cloud.pending_login_url(), None);
    assert!(cloud.signed_in());

    let listed = cloud.discover().unwrap();
    assert_eq!(listed["agents"].as_array().unwrap().len(), 3);
    assert_eq!(listed["org"]["name"], "Team One");
    let text = listed.to_string();
    assert!(!text.contains(&access) && !text.contains("sk-hidden") && !text.contains("r-1"));

    assert_eq!(
        cloud
            .agent_sign_in(&format!("{ONE}/"), Some("a1"))
            .as_deref(),
        Ok(ONE)
    );
    assert_eq!(vault.token(ONE).as_deref(), Some("machine-1"));
    // Two machines claim this URL: neither is trusted.
    assert_eq!(
        cloud.agent_sign_in(TWO, None),
        Err(CloudError::AgentNotFound)
    );
    assert_eq!(
        cloud.agent_sign_in("http://plain.example.net", None),
        Err(CloudError::InsecureUrl)
    );

    assert_eq!(cloud.logout(), [ONE]);
    assert!(!cloud.signed_in() && lock(&vault.0).tokens.is_empty());
    assert!(matches!(
        cloud.renew(ONE),
        Some(Err(CloudError::NotSignedIn))
    ));
    assert!(cloud.renew("https://other.example.net").is_none());
}

#[test]
fn cancel_deny_and_sign_out_never_store_a_session() {
    let base = portal(Box::new(|_| {
        thread::sleep(Duration::from_millis(300));
        (
            200,
            "",
            json!({ "access_token": "late", "refresh_token": "r-late", "expires_in": 900 }),
        )
    }));
    let vault = FakeVault::default();
    let cloud = Arc::new(CloudSession::with_portal(&base, Box::new(vault.clone())));
    let cancelled = LoginOutcome {
        signed_in: false,
        cancelled: true,
    };
    // Deny in the browser.
    let out = cloud.login(|u| {
        browser(u, "error=access_denied");
        Ok(())
    });
    assert_eq!(out, Ok(cancelled));
    // Cancel before the browser returns, sign out during it, and cancel or sign
    // out while the code is being redeemed.
    for (redeeming, sign_out) in [(false, false), (false, true), (true, false), (true, true)] {
        let (tx, rx) = mpsc::channel();
        let c = cloud.clone();
        let run = thread::spawn(move || {
            c.login(|u| {
                if redeeming {
                    browser(u, "code=c-1");
                }
                tx.send(()).unwrap();
                Ok(())
            })
        });
        rx.recv().unwrap();
        thread::sleep(Duration::from_millis(if redeeming { 150 } else { 0 }));
        if sign_out {
            cloud.logout();
        } else {
            assert!(cloud.cancel_login());
        }
        assert_eq!(run.join().unwrap(), Ok(cancelled), "{redeeming} {sign_out}");
        assert!(lock(&vault.0).tokens.is_empty());
    }
    assert!(!cloud.cancel_login());
    // A cancel keeps the session that already exists.
    vault.seed(&base, "kept", LATER);
    let out = cloud.login(|u| {
        browser(u, "error=access_denied");
        Ok(())
    });
    assert_eq!(
        out,
        Ok(LoginOutcome {
            signed_in: true,
            cancelled: true
        })
    );
    assert_eq!(vault.token(&base).as_deref(), Some("kept"));
    assert_eq!(
        cloud.login(|_| Err("no browser".into())),
        Err(CloudError::SignInFailed)
    );
}

#[test]
fn expiry_rotates_once_and_a_dead_session_signs_out() {
    let base = portal(Box::new(|r| {
        if r.line.starts_with("GET") {
            let ok = r.auth == "Bearer fresh-2";
            return if ok {
                (200, "", agents(&[("a1", ONE)]))
            } else {
                (401, "", json!({}))
            };
        }
        match r.body["refresh_token"].as_str() {
            Some("r-0") => (
                200,
                "",
                json!({ "access_token": "fresh-1", "refresh_token": "r-1", "expires_in": 900 }),
            ),
            Some("r-1") => (
                200,
                "",
                json!({ "access_token": "fresh-2", "refresh_token": "r-2", "expires_in": 900 }),
            ),
            _ => (400, "", json!({ "error": "invalid_grant" })),
        }
    }));
    let vault = FakeVault::default();
    let cloud = CloudSession::with_portal(&base, Box::new(vault.clone()));
    // Expired: rotate. Rejected by the listing: rotate once more, then list.
    vault.seed(&base, "expired", 1);
    assert!(cloud.signed_in());
    assert_eq!(cloud.discover().unwrap()["agents"][0]["id"], "a1");
    assert_eq!(vault.load(&base).unwrap().refresh_token, "r-2");
    // The portal refuses the refresh token: signed out, nothing left behind.
    let mut held = vault.load(&base).unwrap();
    held.expires_at = 1;
    vault.store(&base, held).unwrap();
    assert_eq!(cloud.discover(), Err(CloudError::SessionExpired));
    assert!(!cloud.signed_in());
    // The portal being down is not a sign-out.
    let down = CloudSession::with_portal("http://127.0.0.1:1", Box::new(vault.clone()));
    vault.seed("http://127.0.0.1:1", "expired", 1);
    assert_eq!(down.discover(), Err(CloudError::Unavailable));
    assert!(down.signed_in());
}

#[test]
fn exchange_refusals_rate_limit_and_team_switch() {
    let calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = calls.clone();
    let mode = Arc::new(Mutex::new("invalid_target"));
    let now = mode.clone();
    let base = portal(Box::new(move |r| {
        if r.line.starts_with("GET") {
            return (200, "", agents(&[("a1", ONE)]));
        }
        let grant = r.body["grant_type"].as_str().unwrap_or("").to_owned();
        if grant == "refresh_token" {
            return (
                200,
                "",
                json!({ "access_token": "again", "refresh_token": "r-1", "expires_in": 900 }),
            );
        }
        if grant == "authorization_code" {
            return (
                200,
                "",
                json!({ "access_token": jwt("u2", "o2"), "refresh_token": "r-9", "expires_in": 900 }),
            );
        }
        lock(&seen).push(grant);
        match *lock(&now) {
            "slow_down" => (429, "Retry-After: 120\r\n", json!({ "error": "slow_down" })),
            "ok" => (
                200,
                "",
                json!({ "access_token": "machine-1", "expires_in": 300 }),
            ),
            code => (400, "", json!({ "error": code })),
        }
    }));
    let vault = FakeVault::default();
    let cloud = CloudSession::with_portal(&base, Box::new(vault.clone()));
    vault.seed(&base, "tok", LATER);
    assert_eq!(cloud.agent_sign_in(ONE, None), Err(CloudError::AccessLost));
    assert_eq!(lock(&calls).len(), 1);
    // Ambiguous refusal: one forced refresh and one retry, never more.
    *lock(&mode) = "invalid_grant";
    assert_eq!(cloud.agent_sign_in(ONE, None), Err(CloudError::AccessLost));
    assert_eq!(lock(&calls).len(), 3);
    *lock(&mode) = "ok";
    assert_eq!(cloud.agent_sign_in(ONE, None).as_deref(), Ok(ONE));
    assert_eq!(cloud.renew(ONE).unwrap().unwrap().access_token, "machine-1");
    *lock(&mode) = "slow_down";
    assert_eq!(
        cloud.agent_sign_in(ONE, None),
        Err(CloudError::RateLimited(120))
    );
    let sent = lock(&calls).len();
    assert!(matches!(
        cloud.agent_sign_in(ONE, None),
        Err(CloudError::RateLimited(_))
    ));
    assert_eq!(
        lock(&calls).len(),
        sent,
        "no request while the portal asked us to wait"
    );
    // Another person or team: the old machines and their bearers go.
    assert!(vault.token(ONE).is_some());
    let out = cloud.login(|u| {
        browser(u, "code=c-2");
        Ok(())
    });
    assert!(out.unwrap().signed_in);
    assert_eq!(vault.token(ONE), None);
    assert!(cloud.renew(ONE).is_none());
    let saved = vault.load_registry().unwrap();
    assert_eq!(Registry::parse(&saved).owner.as_deref(), Some("u2|o2"));
    assert_eq!(
        Registry::parse("{\"version\":1,\"agents\":{}}"),
        Registry::default()
    );
}
