//! `cloud.*` through the real bridge entry point, against a fake portal on
//! loopback, an in-memory vault and a scripted browser.
use super::*;
use crate::install_test_guards;
use crate::upstream::GatewayPortalUpstream;
use crate::upstream::connection_store::SavedConnection;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::thread;

const PORTAL_TOKEN: &str = "portal-secret-aaaa";
const REFRESH_TOKEN: &str = "refresh-secret-bbbb";
const MACHINE_TOKEN: &str = "machine-secret-cccc";
const MACHINE: &str = "https://one.example.net";

fn reply(s: &mut impl Write, body: &str) {
    let len = body.len();
    let head = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close";
    let _ = write!(s, "{head}\r\nContent-Length: {len}\r\n\r\n{body}");
}
fn read_request(s: &mut impl Read) -> (String, String) {
    let mut r = BufReader::new(s);
    let (mut head, mut len) = (String::new(), 0);
    while !head.ends_with("\r\n\r\n") && r.read_line(&mut head).unwrap_or(0) > 0 {}
    for line in head.lines() {
        if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            len = v.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0; len];
    let _ = r.read_exact(&mut body);
    (head, String::from_utf8_lossy(&body).into_owned())
}
fn serve(answer: impl Fn(&str, &str) -> String + Send + 'static) -> String {
    let ln = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", ln.local_addr().unwrap());
    thread::spawn(move || {
        for s in ln.incoming().flatten() {
            let mut s = s;
            let (head, body) = read_request(&mut s);
            reply(&mut s, &answer(&head, &body));
        }
    });
    base
}
fn portal() -> String {
    serve(|head, body| {
        if head.starts_with("GET /api/agents ") {
            return json!({ "agents": [{ "id": "a1", "name": "Atlas", "status": "RUNNING",
                "dashboardUrl": MACHINE, "dashboardGatewayState": "ready", "adminToken": "sk-x" }],
                "org": { "id": "o1", "name": "Team One", "role": "ADMIN" } })
            .to_string();
        }
        let token = if body.contains("token-exchange") {
            json!({ "access_token": MACHINE_TOKEN, "expires_in": 300 })
        } else {
            json!({ "access_token": PORTAL_TOKEN, "refresh_token": REFRESH_TOKEN, "expires_in": 900 })
        };
        token.to_string()
    })
}

#[derive(Clone, Default)]
struct Vault(Arc<Mutex<HashMap<String, NativeTokenSet>>>);
impl CloudVault for Vault {
    fn load(&self, url: &str) -> Option<NativeTokenSet> {
        self.0.lock().unwrap().get(url).cloned()
    }
    fn store(&self, url: &str, tokens: NativeTokenSet) -> Result<(), String> {
        self.0.lock().unwrap().insert(url.into(), tokens);
        Ok(())
    }
    fn clear(&self, url: &str) {
        self.0.lock().unwrap().remove(url);
    }
    fn load_registry(&self) -> Option<String> {
        None
    }
    fn store_registry(&self, _: &str) {}
}

/// Approves in the "browser" by following the redirect.
fn approve(url: &str) -> Result<(), String> {
    let get = |k: &str| {
        let (_, query) = url.split_once('?').unwrap();
        let hit = query
            .split('&')
            .find_map(|p| p.strip_prefix(k)?.strip_prefix('='));
        hit.unwrap().replace("%3A", ":").replace("%2F", "/")
    };
    let back = format!("{}?code=c1&state={}", get("redirect_uri"), get("state"));
    let mut curl = std::process::Command::new("curl");
    curl.args(["--silent", "--noproxy", "*", "--max-time", "20", "--output"]);
    curl.args([if cfg!(windows) { "NUL" } else { "/dev/null" }, &back]);
    thread::spawn(move || curl.status().unwrap());
    Ok(())
}
/// A new folder path no other test in this process uses.
pub(in crate::upstream::bridge_ops) fn unique_dir(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::env::temp_dir().join(format!("wings-{tag}-{}-{n}", std::process::id()))
}
struct Rig {
    up: Arc<Up>,
    dir: PathBuf,
    vault: Vault,
}
impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
fn rig(open: Opener) -> Rig {
    install_test_guards();
    let dir = unique_dir("cloud");
    std::fs::create_dir_all(&dir).unwrap();
    let up = GatewayPortalUpstream::offline();
    up.set_connection_store_dir(dir.clone());
    let vault = Vault::default();
    let session = CloudSession::with_portal(&portal(), Box::new(vault.clone()));
    let session = Arc::new(session);
    let entry = Entry { session, open };
    sessions().lock().unwrap().insert(Some(dir.clone()), entry);
    let up = Arc::new(up);
    Rig { up, dir, vault }
}
/// The path a page call takes: off-thread when the host says so.
fn call(up: &Arc<Up>, method: &str, args: Value) -> Value {
    let args = args.as_array().unwrap().clone();
    let rx = crate::upstream::bridge_ops::try_spawn_blocking_bridge_call(up, method, &args);
    rx.expect(method).recv_blocking().unwrap()
}

#[test]
fn page_signs_in_lists_connects_and_signs_out_without_seeing_a_token() {
    let r = rig(Arc::new(approve));
    let mut seen = Vec::new();
    let mut ask = |method: &str, args: Value| {
        let out = call(&r.up, method, args);
        seen.push(out.to_string());
        out
    };
    let refused = ask("cloud.discover", json!([]));
    assert_eq!(refused["bridgeError"], copy::CLOUD_NOT_SIGNED_IN);
    assert_eq!(
        ask("cloud.login", json!([])),
        json!({ "ok": true, "signedIn": true })
    );
    assert_eq!(ask("cloud.status", json!([]))["signedIn"], true);
    let list = ask("cloud.discover", json!([]));
    assert_eq!(list["agents"][0]["name"], "Atlas");
    assert_eq!(list["org"]["name"], "Team One");
    let joined = ask("cloud.agentSignIn", json!([MACHINE, "a1"]));
    assert_eq!(joined, json!({ "baseUrl": MACHINE, "connected": true }));
    assert_eq!(r.vault.load(MACHINE).unwrap().access_token, MACHINE_TOKEN);
    let other = ask("cloud.agentSignIn", json!(["https://evil.example.net"]));
    assert_eq!(other["bridgeError"], copy::CLOUD_AGENT_NOT_FOUND);

    // The page then saves the machine; signing out marks it signed out.
    let row = SavedConnection {
        id: "c1".into(),
        kind: "cloud".into(),
        url: MACHINE.into(),
        auth_mode: "oauth".into(),
        oauth_connected: true,
        ..Default::default()
    };
    r.up.with_store(|s| s.save_all(vec![row])).unwrap();
    assert_eq!(
        ask("cloud.logout", json!([])),
        json!({ "ok": true, "signedIn": false })
    );
    assert!(r.vault.0.lock().unwrap().is_empty());
    assert!(!r.up.with_store(|s| s.get("c1")).unwrap().oauth_connected);

    let seen = seen.join("\n");
    for secret in [PORTAL_TOKEN, REFRESH_TOKEN, MACHINE_TOKEN, "sk-x"] {
        assert!(!seen.contains(secret));
    }
    for file in std::fs::read_dir(&r.dir).unwrap().flatten() {
        let text = std::fs::read_to_string(file.path()).unwrap_or_default();
        assert!(!text.contains("-secret-"), "{:?}", file.path());
    }
}

#[test]
fn page_cancels_a_pending_sign_in_and_can_copy_its_link() {
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    let r = rig(Arc::new(move |_| {
        tx.lock().unwrap().send(()).unwrap();
        Ok(())
    }));
    assert_eq!(
        call(&r.up, "cloud.loginUrl", json!([])),
        json!({ "url": null })
    );
    let up = r.up.clone();
    let login = thread::spawn(move || call(&up, "cloud.login", json!([])));
    rx.recv().unwrap();
    let link = call(&r.up, "cloud.loginUrl", json!([]))["url"].clone();
    assert!(link.as_str().unwrap().contains("/oauth/authorize?"));
    assert!(!link.to_string().contains("code_verifier"));
    let ended = json!({ "cancelled": true });
    assert_eq!(call(&r.up, "cloud.cancelLogin", json!([])), ended);
    let out = json!({ "ok": false, "signedIn": false, "cancelled": true });
    assert_eq!(login.join().unwrap(), out);
    assert!(r.vault.0.lock().unwrap().is_empty());
}

#[test]
fn a_request_reaches_the_machine_it_names_or_none() {
    let r = rig(Arc::new(approve));
    let (cloud, gateway) = (
        serve(|_, _| "\"cloud\"".into()),
        serve(|_, _| "\"gateway\"".into()),
    );
    let row = |id: &str, kind: &str| SavedConnection {
        id: id.into(),
        kind: kind.into(),
        url: cloud.clone(),
        auth_mode: "token".into(),
        ..Default::default()
    };
    let rows = vec![row("c1", "cloud"), row("r1", "remote")];
    r.up.with_store(|s| s.save_all(rows)).unwrap();
    r.up.set_connection(Some(wings_protocol::api::Connection {
        url: gateway,
        ..Default::default()
    }));
    let up: &dyn wings_webview::embed::PortalUpstream = &*r.up;
    for (id, want) in [
        ("c1", Some("\"cloud\"")),
        ("r1", Some("\"cloud\"")),
        ("local", Some("\"gateway\"")),
        ("nope", None),
    ] {
        let headers = [("x-hermes-connection-id".to_owned(), id.to_owned())];
        let out = up.api_request("GET", "/api/profiles", None, &headers, b"");
        let got = out.ok().map(|r| String::from_utf8(r.body).unwrap());
        assert_eq!(got.as_deref(), want, "{id}");
    }
}
