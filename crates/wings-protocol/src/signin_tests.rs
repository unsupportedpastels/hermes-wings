use super::protocol::serve;
use super::*;
use crate::credentials::{StoredRecord, clear_runtime_record, sync_runtime_record};

fn result(query: &str) -> Option<Result<String, String>> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let host = listener.local_addr().unwrap();
    let mut client = TcpStream::connect(host).unwrap();
    write!(
        client,
        "GET /callback?{query} HTTP/1.1\r\nHost: {host}\r\n\r\n"
    )
    .unwrap();
    let (mut stream, _) = listener.accept().unwrap();
    callback(
        &mut stream,
        &host.to_string(),
        "qa",
        Instant::now() + Duration::from_secs(3),
    )
}

#[test]
fn browser_return_matches_the_active_login() {
    let want = Some(Ok("test+value".into()));
    assert_eq!(result("state=qa&code=test%2Bvalue"), want);
    assert_eq!(result("state=other&code=unrelated"), None);
    assert_eq!(result("state=qa&state=other&code=stale"), None);
    assert!(matches!(
        result("state=qa&error=access_denied"),
        Some(Err(_))
    ));
}

#[test]
fn gateway_subpath_is_retained_and_local_http_is_opt_in() {
    let (g, exp) = (gateway_base, Some("https://example.org/remote"));
    assert_eq!(g("https://example.org/remote/", false).as_deref(), exp);
    assert!(g("http://localhost:9876", false).is_none());
    assert!(g("http://localhost:9876", true).is_some());
    assert!(g("http://example.org", true).is_none());
    assert!(g("https://example.org/?token=example", true).is_none());
}

#[test]
fn normalize_gateway_url_trims_slash_and_preserves_subpath() {
    let (ok, sub) = (
        "https://gateway.example.test",
        "https://gateway.example.test/hermes",
    );
    assert_eq!(
        preset_origin("https://gateway.example.test/").as_deref(),
        Some(ok)
    );
    for (raw, want) in [
        ("https://gateway.example.test/", ok),
        ("https://GATEWAY.EXAMPLE.TEST:443/hermes/", sub),
        (sub, sub),
    ] {
        assert_eq!(normalize_gateway_url(raw).as_deref(), Some(want));
    }
    for bad in [
        "http://127.0.0.1:8642",
        "http://gateway.example.test",
        "https://user@gateway.example.test",
        "https://gateway.example.test/%2e%2e",
        "https://gateway.example.test/a/..",
        "https://gateway.example.test/hermes?x=1",
    ] {
        assert!(normalize_gateway_url(bad).is_none(), "accepted {bad}");
    }
}

fn send_callback(uri: &str) {
    let u = Url::parse(uri).unwrap();
    let q: HashMap<String, String> = u.query_pairs().into_owned().collect();
    let cb = Url::parse(&q["redirect_uri"]).unwrap();
    let addr = format!("127.0.0.1:{}", cb.port().unwrap());
    let state = q["state"].clone();
    thread::spawn(move || {
        let mut s = TcpStream::connect(&addr).unwrap();
        let _ = write!(
            s,
            "GET /callback?code=cb-code&state={state} HTTP/1.1\r\nHost: {addr}\r\n\r\n"
        );
        let mut sink = Vec::new();
        let _ = s.read_to_end(&mut sink);
    });
}

fn fixture_runtime_headers() -> StoredRecord {
    StoredRecord {
        headers: vec![
            ("CF-Access-Client-Id".into(), "cid-signin".into()),
            ("CF-Access-Client-Secret".into(), "csec-signin".into()),
            ("Authorization".into(), format!("{} stale-hdr", "Bearer")),
            ("Cookie".into(), "sid=spoof".into()),
            ("X-Hermes-Session-Token".into(), "stale-sess".into()),
            ("X-Hermes-Gateway-Ticket".into(), "stale-tkt".into()),
            ("Proxy-Authorization".into(), "Basic c3RhbGU=".into()),
            ("Sec-Fetch-Site".into(), "cross-site".into()),
            ("Content-Type".into(), "text/plain".into()),
        ],
        ..Default::default()
    }
}

#[test]
fn native_signin_attaches_filtered_runtime_headers_and_cloud_omits_them() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.local_addr().unwrap());
    sync_runtime_record(&base, &fixture_runtime_headers());
    let has = |raw: &str, needle: &str| raw.to_ascii_lowercase().lines().any(|l| l == needle);
    let has_key =
        |raw: &str, key: &str| raw.to_ascii_lowercase().lines().any(|l| l.starts_with(key));
    let check_native = move |raw: &str, has_auth: bool, has_json: bool| {
        assert!(has(raw, "cf-access-client-id: cid-signin"), "{raw}");
        assert!(has(raw, "cf-access-client-secret: csec-signin"), "{raw}");
        assert!(!has_key(raw, "cookie:"));
        assert!(!has_key(raw, "x-hermes-session-token:"));
        assert!(!has_key(raw, "x-hermes-gateway-ticket:"));
        assert!(!has_key(raw, "proxy-authorization:"));
        assert!(!has_key(raw, "sec-fetch-site:"));
        if has_auth {
            let want = format!("{}: {} {}", "authorization", "bearer", "fresh-tok");
            assert!(has(raw, &want), "{raw}");
        } else {
            assert!(!has_key(raw, "authorization:"));
        }
        if has_json {
            assert!(has(raw, "content-type: application/json"), "{raw}");
        }
    };
    let srv = thread::spawn(move || {
        serve(
            &server,
            "GET /api/status ",
            |h, _| check_native(h, false, false),
            json!({"auth_required": true, "auth_flows": ["native_pkce"]}),
        );
        serve(
            &server,
            "GET /api/auth/providers ",
            |h, _| check_native(h, false, false),
            json!({"providers": [{"name": "nous", "supports_password": false}]}),
        );
        serve(
            &server,
            "POST /auth/native/token ",
            |h, _| check_native(h, false, true),
            json!({"access_token": "fresh-tok", "token_type": "Bearer"}),
        );
        serve(
            &server,
            "GET /api/auth/me ",
            |h, _| check_native(h, true, false),
            json!({"provider": "nous", "user_id": "u-1"}),
        );
    });
    let stop = AtomicBool::new(false);
    let out = run_with(&base, "", true, &stop, |uri| {
        send_callback(uri);
        Ok(())
    })
    .unwrap();
    clear_runtime_record(&base);
    srv.join().unwrap();
    assert_eq!(out.len(), 1);

    let portal_srv = TcpListener::bind("127.0.0.1:0").unwrap();
    let portal = format!("http://{}", portal_srv.local_addr().unwrap());
    sync_runtime_record(&portal, &fixture_runtime_headers());
    let ps = thread::spawn(move || {
        serve(
            &portal_srv,
            "POST /api/oauth/token ",
            |h, _| {
                assert!(!h.to_ascii_lowercase().contains("cf-access-"));
            },
            json!({"access_token": "subj-tok", "token_type": "Bearer"}),
        );
        serve(
            &portal_srv,
            "GET /api/agents ",
            |h, _| {
                assert!(!h.to_ascii_lowercase().contains("cf-access-"));
            },
            json!({"agents": []}),
        );
    });
    let err = run("", &portal, |uri| {
        send_callback(uri);
        Ok(())
    })
    .err()
    .unwrap();
    clear_runtime_record(&portal);
    ps.join().unwrap();
    assert!(err.contains("No Cloud agents"));
}
