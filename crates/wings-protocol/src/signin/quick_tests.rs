use super::{protocol::serve, *};
use std::sync::mpsc;

#[test]
fn shortcut_is_an_https_origin_and_nothing_more() {
    assert_eq!(
        preset_origin("https://Example.org/\r\n").as_deref(),
        Some("https://example.org")
    );
    for value in [
        "",
        "example.org",
        "http://127.0.0.1",
        "http://example.org",
        "https://example.org/path",
        "https://example.org/?other=xyz",
        "https://example.org/#note",
        "https://user@example.org",
        "https://example.org/a/..",
        "https://example.org\nhttps://other.org",
    ] {
        assert!(preset_origin(value).is_none());
    }
}

fn discovery(server: &TcpListener, name: &str) {
    serve(
        server,
        "GET /api/status ",
        |_, _| {},
        json!({"auth_required":true,"auth_flows":["cookie","native_pkce"]}),
    );
    serve(
        server,
        "GET /api/auth/providers ",
        |_, _| {},
        json!({"providers":[{"name":name,"supports_password":false}]}),
    );
}
#[test]
fn pinned_sign_in_does_not_select_another_provider() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.local_addr().unwrap());
    let handle = thread::spawn(move || discovery(&server, "something-else"));
    let result = run_with(&base, "", true, &AtomicBool::new(false), |_| {
        panic!("no browser launch permitted")
    });
    assert!(
        result
            .err()
            .is_some_and(|e| e.contains("Nous sign-in is not available"))
    );
    handle.join().unwrap();
}
#[test]
fn cancellation_releases_callback_port_without_approval() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let result = receive_code(
        listener,
        &addr.to_string(),
        "test",
        Instant::now() + Duration::from_secs(2),
        &AtomicBool::new(true),
    );
    assert_eq!(result.err().as_deref(), Some(CANCELED));
    assert!(TcpListener::bind(addr).is_ok());
}
fn account_flow(correct_identity: bool) {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.local_addr().unwrap());
    let (sent, expected) = mpsc::channel();
    let service = thread::spawn(move || {
        discovery(&server, "nous");
        let challenge = expected.recv_timeout(Duration::from_secs(15)).unwrap();
        serve(
            &server,
            "POST /auth/native/token ",
            |_, body| {
                assert_eq!(body["code"], "fixture-code");
                let proof = body["code_verifier"].as_str().unwrap();
                assert!(B64.encode(Sha256::digest(proof.as_bytes())) == challenge);
            },
            json!({"access_token":"fixture-credential","token_type":"Bearer","refresh_token":"fixture-unused"}),
        );
        serve(
            &server,
            "GET /api/auth/me ",
            |headers, _| {
                assert!(
                    headers.to_ascii_lowercase().lines().any(|h| h
                        == format!("{}: {} {}", "authorization", "bearer", "fixture-credential"))
                );
            },
            json!({"provider":if correct_identity {"nous"}else{"other"},"user_id":"test-only"}),
        );
    });
    let (pages, page) = mpsc::channel();
    let result = run_with(&base, "", true, &AtomicBool::new(false), |uri| {
        let u = Url::parse(uri).unwrap();
        assert_eq!(u.origin().ascii_serialization(), base);
        assert_eq!(u.path(), "/auth/native/authorize");
        let q: HashMap<String, String> = u.query_pairs().into_owned().collect();
        assert_eq!(q["provider"], "nous");
        assert_eq!(q["code_challenge_method"], "S256");
        assert!(!q.contains_key("code_verifier"));
        sent.send(q["code_challenge"].clone()).unwrap();
        let cb = Url::parse(&q["redirect_uri"]).unwrap();
        assert_eq!(cb.host_str(), Some("127.0.0.1"));
        assert_eq!(cb.path(), "/callback");
        let addr = format!("127.0.0.1:{}", cb.port().unwrap());
        thread::spawn(move || {
            let mut s = TcpStream::connect(&addr).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            write!(
                s,
                "GET /callback?code=fixture-code&state={} HTTP/1.1\r\nHost: {addr}\r\n\r\n",
                q["state"]
            )
            .unwrap();
            let mut text = String::new();
            s.read_to_string(&mut text).unwrap();
            assert!(!text.contains("fixture-") && !text.contains(&q["state"]));
            pages.send(text).unwrap();
        });
        Ok(())
    });
    service.join().unwrap();
    let html = page.recv_timeout(Duration::from_secs(15)).unwrap();
    assert_eq!(html.contains("Signed in to Hermes"), correct_identity);
    assert_eq!(html.contains("Sign-in did not complete"), !correct_identity);
    if correct_identity {
        let choices = result.unwrap();
        assert_eq!(choices.len(), 1);
        let connection = &choices[0].1;
        assert!(
            connection.oauth && connection.url == base && connection.token == "fixture-credential"
        );
    } else {
        assert!(result.is_err());
    }
}
#[test]
fn nous_returns_to_the_gateway_and_confirms_identity() {
    account_flow(true);
}
#[test]
fn a_failed_identity_check_never_shows_success() {
    account_flow(false);
}

#[test]
fn callback_handles_constant_time_state_trailing_bytes_and_oversized_headers() {
    assert!(constant_time_eq(b"abc-123", b"abc-123"));
    assert!(!constant_time_eq(b"abc-123", b"abc-124"));
    assert!(!constant_time_eq(b"abc", b"abcd"));

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let host = addr.to_string();

    // Non-UTF-8 trailing bytes after CRLFCRLF must not reject a valid callback header block.
    let mut c1 = TcpStream::connect(addr).unwrap();
    let mut raw =
        format!("GET /callback?code=ok&state=st-1 HTTP/1.1\r\nHost: {host}\r\n\r\n").into_bytes();
    raw.extend_from_slice(&[0xff, 0xfe]);
    c1.write_all(&raw).unwrap();
    let (mut s1, _) = listener.accept().unwrap();
    assert_eq!(
        callback(
            &mut s1,
            &host,
            "st-1",
            Instant::now() + Duration::from_secs(2)
        ),
        Some(Ok("ok".into()))
    );

    // Oversized header without terminator is rejected cleanly.
    let mut c2 = TcpStream::connect(addr).unwrap();
    let filler = vec![b'a'; 16384];
    let writer = thread::spawn(move || {
        let _ = c2.write_all(&filler);
    });
    let (mut s2, _) = listener.accept().unwrap();
    assert_eq!(
        callback(
            &mut s2,
            &host,
            "st-1",
            Instant::now() + Duration::from_secs(2)
        ),
        None
    );
    let _ = writer.join();
}

#[test]
fn browser_reply_matches_desktop_loopback_pages() {
    // Hermes Desktop native-oauth-login.ts:57-66 & 131-183.
    for (page, expected_heading) in [
        (Page::Done, "&#10003; Signed in to Hermes"),
        (Page::Cancelled, "Sign-in cancelled"),
        (Page::Failed, "Sign-in did not complete"),
    ] {
        let (status, content_type, html) = browser_reply_parts(page);
        assert_eq!(status, "200 OK");
        assert_eq!(content_type, "text/html; charset=utf-8");
        assert_eq!(
            html,
            format!(
                r#"<!doctype html><meta charset="utf-8"><title>Hermes</title><body style="font:15px system-ui;margin:3rem;text-align:center"><h2>{expected_heading}</h2><p>You can close this window and return to the app.</p><script>setTimeout(()=>window.close(),800)</script>"#
            )
        );
        assert!(!html.contains("Hermes Desktop"));
        assert!(!html.contains("Hermes Native"));
    }

    let (inv_status, inv_ct, inv_body) = browser_reply_parts(Page::Invalid);
    assert_eq!(inv_status, "400 Bad Request");
    assert_eq!(inv_ct, "text/plain; charset=utf-8");
    assert_eq!(inv_body, "This sign-in link is no longer valid.");

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let mut client = TcpStream::connect(addr).unwrap();
    let (mut server, _) = listener.accept().unwrap();
    browser_reply(&mut server, Page::Done);
    drop(server);
    let mut resp = String::new();
    client.read_to_string(&mut resp).unwrap();
    assert!(resp.starts_with("HTTP/1.1 200 OK\r\n"));
    assert!(resp.contains("<title>Hermes</title>"));
    assert!(resp.contains("<h2>&#10003; Signed in to Hermes</h2>"));
    assert!(resp.contains("<p>You can close this window and return to the app.</p>"));
    assert!(!resp.contains("Hermes Desktop"));
    assert!(!resp.contains("Hermes Native"));
}

#[test]
fn read_installed_origin_rejects_symlinks_fifo_oversized_and_bad_paths() {
    let base = std::env::temp_dir().join(format!("wings-signin-origin-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let real_dir = base.join("resources");
    fs::create_dir_all(&real_dir).unwrap();
    let ok = real_dir.join("gateway.txt");
    fs::write(&ok, "https://Example.ORG/\n").unwrap();
    assert_eq!(
        read_installed_origin(&ok).as_deref(),
        Some("https://example.org")
    );
    assert_eq!(read_installed_origin(Path::new("gateway.txt")), None);
    assert_eq!(read_installed_origin(&real_dir), None);
    assert_eq!(
        read_installed_origin(Path::new(&format!("{}/", ok.display()))),
        None
    );
    assert_eq!(
        read_installed_origin(Path::new(&format!("{}/.", ok.display()))),
        None
    );

    let big = real_dir.join("big.txt");
    fs::write(&big, "https://example.org/".to_owned() + &" ".repeat(240)).unwrap();
    assert_eq!(read_installed_origin(&big), None);
    let bad = real_dir.join("bad.txt");
    fs::write(&bad, "http://example.org").unwrap();
    assert_eq!(read_installed_origin(&bad), None);

    #[cfg(unix)]
    {
        assert_ne!(open_nofollow_nonblock(), 0);
        let file_link = real_dir.join("link.txt");
        std::os::unix::fs::symlink(&ok, &file_link).unwrap();
        assert_eq!(read_installed_origin(&file_link), None);

        let dir_link = base.join("res-link");
        std::os::unix::fs::symlink(&real_dir, &dir_link).unwrap();
        assert_eq!(read_installed_origin(&dir_link.join("gateway.txt")), None);
        assert_eq!(
            read_installed_origin(Path::new(&format!("{}/./gateway.txt", dir_link.display()))),
            None
        );

        let fifo = real_dir.join("pipe.txt");
        let st = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(st.success());
        assert_eq!(read_installed_origin(&fifo), None);
    }
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn cloud_connections_stops_when_canceled() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.local_addr().unwrap());
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let stop_srv = stop.clone();
    let handle = thread::spawn(move || {
        serve(
            &server,
            "GET /api/agents ",
            |_, _| {
                stop_srv.store(true, Ordering::Release);
            },
            json!({"agents":[{"id":"a","dashboardUrl":"https://a.example.net"}]}),
        );
        server.set_nonblocking(true).unwrap();
        server.accept().err().map(|e| e.kind())
    });
    let client = Client::builder().no_proxy().build().unwrap();
    let err = cloud_connections(&client, &base, "subj", &stop)
        .err()
        .unwrap();
    assert_eq!(err, CANCELED);
    assert_eq!(handle.join().unwrap(), Some(ErrorKind::WouldBlock));
}
