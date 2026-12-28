use super::*;
use crate::signin::protocol::serve;
use base64::Engine;
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    thread,
};

fn server() -> (TcpListener, String) {
    let s = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/base", s.local_addr().unwrap());
    (s, url)
}
struct Install(String);
impl LocalInstall for Install {
    fn api_origin(&self) -> &str {
        &self.0
    }
    fn ticket(&self, method: &str, url: &str, body: Option<&Value>) -> Result<String> {
        assert!(url.starts_with(&format!("{}/api/cloud/machines", self.0)));
        assert_eq!(method == "POST", body.is_some());
        Ok(format!("fixture-{method}"))
    }
}
fn local(url: String) -> Arc<dyn LocalInstall> {
    Arc::new(Install(url.trim_end_matches("/base").into()))
}
fn gateway(url: String) -> Connection {
    Connection {
        url,
        oauth: true,
        token: "fixture-gateway".into(),
        profile: "research".into(),
    }
}
fn snapshot(person: &str) -> Value {
    let id = format!("{person}:lab");
    json!({"accounts":[{"account":{"id":id,"userId":person,"source":"install","org":{"id":"lab","name":"Lab"},"canConnect":true},"state":"ready","listedAt":111,"machines":[
       {"id":"m1","accountId":id,"name":"One","status":"RUNNING","connectionId":"server-row"},
       {"id":"m2","accountId":id,"name":"Two","status":"STOPPED","dashboardUrl":null,"disconnected":true}
    ]}],"self":{"machineId":"m1"}})
}
fn listed(m: &Machines) -> &Snapshot {
    match m.view() {
        View::Listed(s) => s,
        other => panic!("Unexpected {other:?}"),
    }
}
#[test]
fn install_snapshot_refresh_account_replacement_logout() {
    let (s, url) = server();
    let h = thread::spawn(move || {
        serve(
            &s,
            "GET /api/cloud/machines ",
            |headers, _| {
                assert!(
                    headers
                        .to_lowercase()
                        .contains("x-hermes-gateway-ticket: fixture-get")
                );
                assert!(!headers.to_lowercase().contains("profile"));
            },
            snapshot("first"),
        );
        serve(
            &s,
            "POST /api/cloud/machines/refresh ",
            |_, b| assert_eq!(b, json!({"accountId":"first:lab"})),
            snapshot("second"),
        );
        serve(
            &s,
            "GET /api/cloud/machines ",
            |_, _| {},
            json!({"accounts":[]}),
        );
    });
    let mut m = Machines::default();
    let c = local(url);
    let first = m.bind_install(c).unwrap().run();
    assert!(m.finish(first));
    let a = &listed(&m).accounts[0];
    assert_eq!(a.machines.len(), 2);
    assert!(a.machines[0].is_self);
    assert!(a.machines[1].disconnected);
    let j = m.refresh().unwrap();
    assert!(m.refresh().is_none());
    assert!(m.finish(j.run()));
    assert_eq!(listed(&m).accounts[0].user_id.as_deref(), Some("second"));
    let j = m.snapshot().unwrap();
    assert!(m.finish(j.run()));
    assert_eq!(m.view(), &View::SignIn(Handoff::InstallNous));
    h.join().unwrap();
}
#[test]
fn remote_viewer_is_not_install_or_cloud_consent() {
    let (s, url) = server();
    let h = thread::spawn(move || {
        serve(
            &s,
            "GET /base/api/auth/me ",
            |h, _| assert!(h.contains("fixture-gateway")),
            json!({"user_id":"visitor","provider":"nous","org_id":"lab","display_name":"Visitor"}),
        )
    });
    let mut m = Machines::default();
    let result = m.bind_gateway(&gateway(url)).unwrap().run();
    assert!(m.finish(result));
    h.join().unwrap();
    assert_eq!(m.viewer().unwrap().user_id, "visitor");
    assert_eq!(m.view(), &View::SignIn(Handoff::PortalBrowser));
    assert!(
        m.bind_install(local("https://remote.invalid".into()))
            .is_err()
    );
    assert!(m.bind_gateway(&gateway(PORTAL.into())).is_err());
}
#[test]
fn scope_refused_even_after_successful_listing_is_not_empty() {
    let mut body = snapshot("a");
    body["accounts"][0]["errorCode"] = json!("cloud_scope_required");
    let s = install_snapshot(body.clone(), None).unwrap();
    assert_eq!(s.accounts[0].handoff(), Some(Handoff::InstallNous));
    body["accounts"][0]["machines"][0]["accountId"] = json!("b:lab");
    assert_eq!(install_snapshot(body, None), Err(Failure::Invalid));
    assert_eq!(
        install_snapshot(json!({"agents":[]}), None),
        Err(Failure::Invalid)
    );
}
#[test]
fn late_results_do_not_cross_rebind_or_sign_out() {
    let mut m = Machines::default();
    let mut read = |user: &'static str| {
        let (s, url) = server();
        let h =
            thread::spawn(move || serve(&s, "GET /api/cloud/machines ", |_, _| {}, snapshot(user)));
        let done = m.bind_install(local(url)).unwrap().run();
        h.join().unwrap();
        done
    };
    let old = read("old");
    let current = read("new");
    assert!(m.finish(current));
    assert!(!m.finish(old));
    assert_eq!(listed(&m).accounts[0].id.as_deref(), Some("new:lab"));
    let pending = m.refresh().unwrap();
    m.logout();
    assert!(!m.finish(pending.run()));
    assert!(m.refresh().is_none());
    assert!(matches!(m.view(), View::SignedOut));
}
fn grant(person: &str, serial: u8) -> Value {
    let claims = B64.encode(json!({"sub":person,"org_id":"lab","name":"Scientist"}).to_string());
    json!({"access_token":format!("unit.{claims}.{serial}"),"refresh_token":format!("rotate-{serial}"),"expires_in":300,"scope":"agents:read agents:connect"})
}
fn browser(raw: &str) -> std::result::Result<(), String> {
    let url = Url::parse(raw).unwrap();
    assert_eq!(url.path(), "/base/oauth/authorize");
    assert!(raw.contains("scope=agents%3Aread%20agents%3Aconnect"));
    let q: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(q["client_id"], "hermes-desktop");
    assert_eq!(q["code_challenge_method"], "S256");
    let callback = Url::parse(&q["redirect_uri"]).unwrap();
    assert_eq!(callback.host_str(), Some("127.0.0.1"));
    let addr = format!("127.0.0.1:{}", callback.port().unwrap());
    let mut socket = TcpStream::connect(&addr).unwrap();
    write!(
        socket,
        "GET /callback?code=synthetic&state={} HTTP/1.1\r\nHost: {addr}\r\n\r\n",
        q["state"]
    )
    .unwrap();
    Ok(())
}
fn refused(s: &TcpListener, status: u16, body: Value) {
    use std::io::{BufRead, BufReader};
    let (mut socket, _) = s.accept().unwrap();
    let mut headers = String::new();
    let mut r = BufReader::new(&mut socket);
    while !headers.ends_with("\r\n\r\n") {
        assert!(r.read_line(&mut headers).unwrap() > 0);
    }
    assert!(headers.starts_with("GET /base/api/agents "));
    assert!(!headers.contains("fixture-gateway"));
    write!(
        socket,
        "HTTP/1.1 {status} refused\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.to_string().len()
    )
    .unwrap();
}
fn list(s: &TcpListener, person: &str, serial: u8, agents: Value) {
    serve(
        s,
        "GET /base/api/agents ",
        |h, _| {
            assert!(h.contains(grant(person, serial)["access_token"].as_str().unwrap()));
            assert!(!h.contains("fixture-gateway"));
            assert!(!h.to_lowercase().contains("cookie:"));
        },
        json!({"agents":agents,"org":{"id":"lab","name":"Lab"}}),
    )
}
fn login(s: &TcpListener, user: &str) {
    serve(
        s,
        "POST /base/api/oauth/token ",
        |h, b| {
            assert!(!h.to_lowercase().contains("authorization:"));
            assert_eq!(b["client_id"], "hermes-desktop");
            assert_eq!(b["grant_type"], "authorization_code");
        },
        grant(user, 1),
    );
}
#[test]
fn direct_cloud_browser_two_machines_rotate_once_and_replace_account() {
    let (s, base) = server();
    let h = thread::spawn(move || {
        login(&s, "one");
        list(
            &s,
            "one",
            1,
            json!([{"id":"m1","dashboardUrl":"https://one.invalid/"},{"id":"m2","name":"Waiting","status":"STOPPED","dashboardUrl":null}]),
        );
        refused(&s, 401, json!({}));
        serve(
            &s,
            "POST /base/api/oauth/token ",
            |h, b| {
                assert!(!h.to_lowercase().contains("authorization:"));
                assert!(
                    b == json!({"grant_type":"refresh_token","refresh_token":"rotate-1","client_id":"hermes-desktop"})
                );
            },
            grant("one", 2),
        );
        list(&s, "one", 2, json!([{"id":"stale"}]));
        login(&s, "two");
        list(&s, "two", 1, json!([{"id":"new"}]));
        refused(&s, 403, json!({"error":"insufficient_scope"}));
    });
    let mut m = Machines::default();
    let first = m.begin_portal().run_at(&base, browser);
    assert!(m.finish(first));
    let a = &listed(&m).accounts[0];
    assert_eq!(a.id.as_deref(), Some("one:lab"));
    assert_eq!(a.machines.len(), 2);
    assert_eq!(a.machines[1].dashboard(), None);
    let stale = m.refresh().unwrap().run_at(&base, |_| panic!());
    let next = m.begin_portal();
    assert_eq!(m.view(), &View::Loading);
    assert!(m.finish(next.run_at(&base, browser)));
    assert!(!m.finish(stale));
    let a = &listed(&m).accounts[0];
    assert_eq!(a.id.as_deref(), Some("two:lab"));
    assert_eq!(a.machines[0].id, "new");
    let refresh = m.refresh().unwrap().run_at(&base, |_| panic!());
    assert!(m.finish(refresh));
    assert_eq!(m.view(), &View::SignIn(Handoff::PortalBrowser));
    assert!(m.refresh().is_none());
    h.join().unwrap();
}
#[test]
fn retry_uses_rotated_session_and_logout_drops_completed_refresh() {
    let (s, base) = server();
    let h = thread::spawn(move || {
        login(&s, "a");
        refused(&s, 401, json!({}));
        serve(&s, "POST /base/api/oauth/token ", |_, _| {}, grant("a", 2));
        refused(&s, 503, json!({}));
        list(&s, "a", 2, json!([]));
        list(&s, "a", 2, json!([{"id":"late"}]));
    });
    let mut m = Machines::default();
    let done = m.begin_portal().run_at(&base, browser);
    assert!(m.finish(done));
    assert_eq!(m.view(), &View::Failed(Failure::Unavailable));
    let next = m.refresh().unwrap().run_at(&base, |_| panic!());
    assert!(m.finish(next));
    assert!(listed(&m).accounts[0].machines.is_empty());
    let late = m.refresh().unwrap().run_at(&base, |_| panic!());
    m.logout();
    assert!(!m.finish(late));
    assert!(m.viewer().is_none());
    assert!(m.current_gateway().is_none());
    assert_eq!(m.view(), &View::SignedOut);
    h.join().unwrap();
}

#[test]
fn scope_handoff_and_distinct_self_and_window() {
    let mut body = snapshot("a");
    body["accounts"][0]["machines"][1]["dashboardUrl"] = json!("https://active.invalid/");
    let s = install_snapshot(body, Some("https://active.invalid")).unwrap();
    let rows = &s.accounts[0].machines;
    assert!(rows[0].is_self && !rows[0].is_current_gateway);
    assert!(rows[1].is_current_gateway && !rows[1].is_self);
    let mut body = grant("a", 1);
    body["scope"] = json!("profile");
    assert!(matches!(
        PortalSession::new(&body),
        Err(Failure::SignIn(Handoff::PortalBrowser))
    ));
    assert_eq!(
        Handoff::InstallNous.provider_target(),
        Some(ProviderTarget {
            provider: "nous",
            connection_id: "local",
            profile: "default",
            auth_host: true
        })
    );
    assert!(Handoff::PortalBrowser.provider_target().is_none());
}
#[test]
fn no_ambient_redirect_and_no_remote_install_fallback() {
    let (s, url) = server();
    let (other, target) = server();
    let t = thread::spawn(move || {
        let (mut socket, _) = s.accept().unwrap();
        let mut bytes = [0; 2048];
        assert!(socket.read(&mut bytes).unwrap() > 0);
        write!(socket,"HTTP/1.1 307 Temporary Redirect\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
    });
    let mut m = Machines::default();
    let done = m.bind_gateway(&gateway(url)).unwrap().run();
    assert!(m.finish(done));
    assert_eq!(m.view(), &View::Failed(Failure::Unavailable));
    assert!(m.refresh().is_none());
    other.set_nonblocking(true).unwrap();
    assert_eq!(
        other.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    t.join().unwrap();
}

struct AnyCloudInstall(String);
impl LocalInstall for AnyCloudInstall {
    fn api_origin(&self) -> &str {
        &self.0
    }
    fn ticket(&self, method: &str, url: &str, body: Option<&Value>) -> Result<String> {
        assert!(url.starts_with(&format!("{}/api/cloud/", self.0)));
        assert_eq!(method == "POST", body.is_some());
        Ok(format!("ticket-{method}"))
    }
}

#[test]
fn start_and_connect_use_account_query_accept_202_and_guard_busy_and_ids() {
    use std::io::{BufRead, BufReader};
    let (s, url) = server();
    let origin = url.trim_end_matches("/base").to_owned();
    let h = thread::spawn(move || {
        serve(&s, "GET /api/cloud/machines ", |_, _| {}, snapshot("first"));
        // 202 Accepted from POST /api/cloud/agents/m2/start?account=first%3Alab returns {agent}, not snapshot.
        let (mut sock, _) = s.accept().unwrap();
        let mut r = BufReader::new(&mut sock);
        let mut req = String::new();
        while !req.ends_with("\r\n\r\n") {
            assert!(r.read_line(&mut req).unwrap() > 0);
        }
        assert!(
            req.starts_with("POST /api/cloud/agents/m2/start?account=first%3Alab "),
            "unexpected start req: {req}"
        );
        let body = r#"{"agent":{"id":"m2","status":"STARTING"}}"#;
        write!(
            sock,
            "HTTP/1.1 202 Accepted\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        // Follow-up snapshot fetch after 202 start.
        serve(&s, "GET /api/cloud/machines ", |_, _| {}, snapshot("first"));
        // Connect uses ?account= and returns snapshot directly.
        serve(
            &s,
            "POST /api/cloud/agents/m2/connect?account=first%3Alab ",
            |_, b| assert_eq!(b, json!({})),
            snapshot("first"),
        );
        // Traversal id rejected before any request or ticket mint.
        let mut bad = snapshot("first");
        bad["accounts"][0]["machines"][0]["id"] = json!("../machines/refresh");
        serve(&s, "GET /api/cloud/machines ", |_, _| {}, bad);
    });
    let mut m = Machines::default();
    let install: Arc<dyn LocalInstall> = Arc::new(AnyCloudInstall(origin));
    let done = m.bind_install(install).unwrap().run();
    assert!(m.finish(done));
    assert!(listed(&m).accounts[0].machines[1].disconnected);

    let start_job = m.start_machine(0, 1).unwrap();
    // connect_machine while busy must return None without clearing disconnected state.
    assert!(m.connect_machine(0, 1).is_none());
    assert!(listed(&m).accounts[0].machines[1].disconnected);
    assert!(m.finish(start_job.run()));
    assert!(matches!(m.view(), View::Listed(_)));

    let conn_job = m.connect_machine(0, 1).unwrap();
    assert!(m.finish(conn_job.run()));
    assert!(matches!(m.view(), View::Listed(_)));

    let bad_snap = m.snapshot().unwrap().run();
    assert!(m.finish(bad_snap));
    let bad_start = m.start_machine(0, 0).unwrap().run();
    assert!(m.finish(bad_start));
    assert_eq!(m.view(), &View::Failed(Failure::Invalid));
    h.join().unwrap();
}

#[test]
fn disconnect_machine_persists_across_refresh_and_clears_on_logout() {
    let (s, url) = server();
    let origin = url.trim_end_matches("/base").to_owned();
    let h = thread::spawn(move || {
        for _ in 0..3 {
            serve(&s, "GET /api/cloud/machines ", |_, _| {}, snapshot("first"));
        }
    });
    let mut m = Machines::default();
    let done = m
        .bind_install(Arc::new(AnyCloudInstall(origin.clone())))
        .unwrap()
        .run();
    assert!(m.finish(done));
    assert!(!listed(&m).accounts[0].machines[0].disconnected);
    assert!(m.disconnect_machine(0, 0));
    assert!(listed(&m).accounts[0].machines[0].disconnected);

    let snap = m.snapshot().unwrap().run();
    assert!(m.finish(snap));
    assert!(listed(&m).accounts[0].machines[0].disconnected);

    m.logout();
    let rebound = m
        .bind_install(Arc::new(AnyCloudInstall(origin)))
        .unwrap()
        .run();
    assert!(m.finish(rebound));
    assert!(!listed(&m).accounts[0].machines[0].disconnected);
    h.join().unwrap();
}

#[test]
fn add_portal_account_coalesces_busy_ops_and_isolates_auth_url() {
    let (s, base) = server();
    let h = thread::spawn(move || {
        login(&s, "one");
        list(
            &s,
            "one",
            1,
            json!([{"id":"m1","dashboardUrl":"https://one.invalid/"}]),
        );
    });
    let mut m = Machines::default();
    let done = m.begin_portal().run_at(&base, browser);
    assert!(m.finish(done));
    h.join().unwrap();
    assert!(m.disconnect_machine(0, 0));

    let add = m.add_portal_account();
    assert!(m.busy());
    assert!(m.snapshot().is_none());
    assert!(m.refresh().is_none());
    assert!(m.refresh_account(None).is_none());
    assert!(m.start_machine(0, 0).is_none());
    assert!(m.connect_machine(0, 0).is_none());
    assert!(!add.stop.load(Ordering::Acquire));
    assert!(listed(&m).accounts[0].machines[0].disconnected);

    let first = m.begin_portal();
    let first_slot = first.auth_url.clone();
    *first_slot.lock().unwrap() = Some("https://first.invalid/auth".into());
    let _second = m.begin_portal();
    m.set_pending_sign_in_url_for_test(Some("https://second.invalid/auth".into()));
    *first_slot.lock().unwrap() = None;
    assert_eq!(
        m.pending_sign_in_url().as_deref(),
        Some("https://second.invalid/auth")
    );
}

struct FixedTicketInstall(String, &'static str);
impl LocalInstall for FixedTicketInstall {
    fn api_origin(&self) -> &str {
        &self.0
    }
    fn ticket(&self, _method: &str, _url: &str, _body: Option<&Value>) -> Result<String> {
        Ok(self.1.to_owned())
    }
}

#[test]
fn gateway_and_portal_reject_control_urls_and_non_graphic_tokens() {
    let mut m = Machines::default();
    for bad_url in [
        "https://example.invalid\\a",
        "https://example.invalid\r\n/a",
        "https://example.invalid/a\x01b",
        "https://example.invalid/a\x7fb",
    ] {
        assert_eq!(
            m.bind_gateway(&gateway(bad_url.into())).err(),
            Some(Failure::Invalid),
            "url={bad_url:?}"
        );
    }
    for bad_tok in ["tok bad", "tok\tbad", "tok\r\n", "tok\x7f"] {
        let mut c = gateway("https://example.invalid".into());
        c.token = bad_tok.into();
        assert_eq!(
            m.bind_gateway(&c).err(),
            Some(Failure::Invalid),
            "token={bad_tok:?}"
        );
    }
    let mut empty_c = gateway("https://example.invalid".into());
    empty_c.token.clear();
    assert_eq!(
        m.bind_gateway(&empty_c).err(),
        Some(Failure::SignIn(Handoff::Gateway))
    );

    let (s, url) = server();
    let origin = url.trim_end_matches("/base").to_owned();
    s.set_nonblocking(true).unwrap();
    for bad_ticket in ["", "bad ticket", "bad\tticket", "bad\r\n", "bad\x7f"] {
        let done = m
            .bind_install(Arc::new(FixedTicketInstall(origin.clone(), bad_ticket)))
            .unwrap()
            .run();
        assert!(m.finish(done));
        assert_eq!(
            m.view(),
            &View::Failed(Failure::Denied),
            "ticket={bad_ticket:?}"
        );
    }
    assert_eq!(
        s.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );

    for bad_refresh in ["ref bad", "ref\tbad", "ref\nbad", "ref\x7f"] {
        let mut body = grant("a", 1);
        body["refresh_token"] = json!(bad_refresh);
        assert_eq!(
            PortalSession::new(&body).err(),
            Some(Failure::Invalid),
            "refresh={bad_refresh:?}"
        );
    }
}

#[test]
fn snapshot_bounds_lists_and_mark_connected_requires_unique_url() {
    let too_many_machines: Vec<Value> = (0..=types::MAX_MACHINES)
        .map(|i| json!({"id": format!("m{i}")}))
        .collect();
    assert_eq!(
        rows(Value::Array(too_many_machines), None, None, None, true),
        Err(Failure::Invalid)
    );
    let too_many_accounts: Vec<Value> = (0..=types::MAX_ACCOUNTS)
        .map(|i| json!({"account": {"id": format!("u:o{i}"), "userId": "u"}, "state": "ready", "machines": []}))
        .collect();
    assert_eq!(
        install_snapshot(json!({"accounts": too_many_accounts}), None),
        Err(Failure::Invalid)
    );

    let mut m = Machines::default();
    let done = m.begin_portal().fixture_listing(
        "alice",
        true,
        Ok(json!({"agents": [
            {"id": "d1", "dashboardUrl": "https://dup.invalid/"},
            {"id": "d2", "dashboardUrl": "https://dup.invalid"},
            {"id": "u1", "dashboardUrl": "https://uniq.invalid/"}
        ]})),
    );
    assert!(m.finish(done));
    m.mark_connected("https://dup.invalid");
    assert!(
        listed(&m).accounts[0]
            .machines
            .iter()
            .all(|row| !row.is_current_gateway)
    );
    m.mark_connected("https://uniq.invalid");
    let flags: Vec<bool> = listed(&m).accounts[0]
        .machines
        .iter()
        .map(|row| row.is_current_gateway)
        .collect();
    assert_eq!(flags, vec![false, false, true]);
}

#[test]
fn refresh_account_targets_explicit_id_or_all_and_disconnect_bounds() {
    let mut m = Machines::default();
    assert!(!m.disconnect_machine(0, 0));
    let (s, url) = server();
    let h = thread::spawn(move || {
        serve(&s, "GET /api/cloud/machines ", |_, _| {}, snapshot("first"));
        serve(
            &s,
            "POST /api/cloud/machines/refresh ",
            |_, b| assert_eq!(b, json!({"accountId": "custom:lab"})),
            snapshot("first"),
        );
        serve(
            &s,
            "POST /api/cloud/machines/refresh ",
            |_, b| assert_eq!(b, json!({})),
            snapshot("second"),
        );
    });
    let init = m.bind_install(local(url)).unwrap().run();
    assert!(m.finish(init));
    assert!(!m.disconnect_machine(0, 99));
    assert!(!m.disconnect_machine(99, 0));
    let scoped = m.refresh_account(Some("custom:lab".into())).unwrap().run();
    assert!(m.finish(scoped));
    let all = m.refresh_account(None).unwrap().run();
    assert!(m.finish(all));
    assert_eq!(listed(&m).accounts[0].user_id.as_deref(), Some("second"));
    h.join().unwrap();
}

#[test]
fn add_portal_account_merges_distinct_and_replaces_matching_id() {
    let mut m = Machines::default();
    let first = m.begin_portal().fixture_listing(
        "alice",
        true,
        Ok(json!({"org": {"id": "org1", "name": "Org 1"}, "agents": [{"id": "m1"}]})),
    );
    assert!(m.finish(first));
    assert!(m.disconnect_machine(0, 0));
    let second = m.add_portal_account().fixture_listing(
        "bob",
        true,
        Ok(json!({"org": {"id": "org2", "name": "Org 2"}, "agents": [{"id": "m2"}]})),
    );
    assert!(m.finish(second));
    assert_eq!(listed(&m).accounts.len(), 2);
    let updated = m.add_portal_account().fixture_listing(
        "alice",
        true,
        Ok(json!({"org": {"id": "org1", "name": "Org 1"}, "agents": [{"id": "m1"}, {"id": "m3"}]})),
    );
    assert!(m.finish(updated));
    let snap = listed(&m);
    assert_eq!(snap.accounts.len(), 2);
    assert_eq!(snap.accounts[0].machines.len(), 2);
    assert!(snap.accounts[0].machines[0].disconnected);
    assert_eq!(snap.accounts[1].id.as_deref(), Some("bob:org2"));
}
