use super::*;
use crate::credentials::{NativeTokenSet, StoredRecord, clear_runtime_record, sync_runtime_record};
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::Arc,
};

fn read_request_head(stream: &mut TcpStream) -> String {
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let mut head_end = None;
    let mut content_len = 0usize;
    while let Ok(n) = stream.read(&mut tmp) {
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
        if head_end.is_none()
            && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
        {
            head_end = Some(pos + 4);
            for line in String::from_utf8_lossy(&buf[..pos]).split("\r\n").skip(1) {
                if let Some((k, v)) = line.split_once(':')
                    && k.eq_ignore_ascii_case("content-length")
                {
                    content_len = v.trim().parse().unwrap_or(0);
                }
            }
        }
        if let Some(end) = head_end
            && buf.len() >= end + content_len
        {
            break;
        }
    }
    let end = head_end.unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

/// Longest a test server waits for a connection or for its test to finish, so
/// a request that never arrives fails the test instead of hanging it.
const SERVER_WAIT: Duration = Duration::from_secs(10);

fn accept_bounded(listener: &TcpListener) -> TcpStream {
    let give_up = Instant::now() + SERVER_WAIT;
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                // macOS hands the listener's non-blocking mode to the new socket.
                stream.set_nonblocking(false).unwrap();
                return stream;
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(
                    Instant::now() < give_up,
                    "no request within {SERVER_WAIT:?}"
                );
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(e) => panic!("accept failed: {e}"),
        }
    }
}

fn spawn_raw(
    count: usize,
    handler: impl Fn(usize, &str, &mut TcpStream) + Send + 'static,
) -> (String, Arc<Mutex<Vec<String>>>, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_bg = Arc::clone(&seen);
    let handle = std::thread::spawn(move || {
        for idx in 0..count {
            let mut stream = accept_bounded(&listener);
            let head = read_request_head(&mut stream);
            seen_bg.lock().unwrap().push(head.clone());
            handler(idx, &head, &mut stream);
        }
    });
    (base, seen, handle)
}

fn spawn_seq(
    replies: Vec<(&'static str, String)>,
) -> (String, Arc<Mutex<Vec<String>>>, std::thread::JoinHandle<()>) {
    let count = replies.len();
    spawn_raw(count, move |idx, _, stream| {
        let (status, ref body) = replies[idx];
        let resp = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(resp.as_bytes());
        let _ = stream.flush();
    })
}

fn seed_oauth(base: &str, access: &str, refresh: &str, headers: Vec<(String, String)>) {
    sync_runtime_record(
        base,
        &StoredRecord {
            oauth: Some(NativeTokenSet {
                access_token: access.into(),
                refresh_token: refresh.into(),
                expires_at: 2_500_000_000,
                provider: "nous".into(),
                user_id: "u-test".into(),
                ..Default::default()
            }),
            headers,
            ..Default::default()
        },
    );
}

#[test]
fn loopback_detection_gates_no_proxy_to_local_hosts_only() {
    for local in [
        "http://127.0.0.1:8642",
        "https://127.0.0.1:8642",
        "http://[::1]:8642",
        "https://[::1]:8642",
        "https://localhost:8642",
        "https://LOCALHOST:8642",
    ] {
        assert!(
            is_loopback(&Url::parse(local).unwrap()),
            "expected loopback: {local}"
        );
    }
    for remote in [
        "https://gateway.example.test",
        "https://localhost.example.test",
        "https://198.51.100.10:8642",
    ] {
        assert!(
            !is_loopback(&Url::parse(remote).unwrap()),
            "expected remote: {remote}"
        );
    }
}

#[test]
fn fetch_uses_fresh_runtime_bearer_and_filtered_runtime_headers() {
    let body = json!({
        "session_id": "s1",
        "profile": "default",
        "messages": [{"id": 1, "role": "user", "content": "older"}],
        "pagination": {"limit": 120, "order": "latest", "returned": 1, "has_more": false, "next_cursor": null}
    })
    .to_string();
    let (base, seen, server) = spawn_seq(vec![("200 OK", body)]);
    seed_oauth(
        &base,
        "fresh-bearer-sample",
        "refresh-sample",
        vec![
            ("CF-Access-Client-Id".into(), "cid-sample".into()),
            ("Host".into(), "spoof.example.test".into()),
            ("Origin".into(), "https://spoof.example.test".into()),
            ("Authorization".into(), "Bearer header-stale-sample".into()),
        ],
    );
    let conn = Connection {
        url: base.clone(),
        token: "stale-conn-sample".into(),
        oauth: true,
        profile: "default".into(),
    };
    let page = fetch(&conn, "s1", &[], &Kind::Older("cur-1".into()), Vec::new()).unwrap();
    server.join().unwrap();
    clear_runtime_record(&base);

    assert_eq!(page.rows.len(), 1);
    let lower = seen.lock().unwrap()[0].to_ascii_lowercase();
    let expected_auth = format!("{}: {} fresh-bearer-sample\r\n", "authorization", "bearer");
    assert!(lower.contains(&expected_auth), "head: {lower}");
    assert!(
        lower.contains("cf-access-client-id: cid-sample\r\n"),
        "head: {lower}"
    );
    assert!(!lower.contains("stale-conn-sample"), "head: {lower}");
    assert!(!lower.contains("header-stale-sample"), "head: {lower}");
    assert!(!lower.contains("spoof.example.test"), "head: {lower}");
}

#[test]
fn fetch_force_refreshes_on_401_and_retries_once() {
    let refresh_body = json!({
        "access_token": "rotated-bearer-sample",
        "refresh_token": "rotated-refresh-sample",
        "expires_at": 2_500_000_000_i64
    })
    .to_string();
    let ok_body = json!({
        "session_id": "s2",
        "profile": "default",
        "messages": [{"id": 2, "role": "assistant", "content": "recovered"}],
        "pagination": {"limit": 120, "order": "latest", "returned": 1, "has_more": false, "next_cursor": null}
    })
    .to_string();
    let (base, seen, server) = spawn_seq(vec![
        ("401 Unauthorized", "{}".into()),
        ("200 OK", refresh_body),
        ("200 OK", ok_body),
    ]);
    seed_oauth(
        &base,
        "revoked-bearer-sample",
        "valid-refresh-sample",
        Vec::new(),
    );
    let conn = Connection {
        url: base.clone(),
        token: "revoked-bearer-sample".into(),
        oauth: true,
        profile: "default".into(),
    };
    let page = fetch(&conn, "s2", &[], &Kind::Tail, Vec::new()).unwrap();
    server.join().unwrap();
    clear_runtime_record(&base);

    assert_eq!(page.rows.len(), 1);
    let heads = seen.lock().unwrap();
    assert_eq!(heads.len(), 3);
    assert!(heads[1].starts_with("POST /auth/native/refresh HTTP/1.1\r\n"));
    let expected_retry = format!(
        "{}: {} rotated-bearer-sample\r\n",
        "authorization", "bearer"
    );
    assert!(heads[2].to_ascii_lowercase().contains(&expected_retry));
}

#[test]
fn fetch_401_refreshes_once_across_shrink_loop_and_reuses_sibling_rotation() {
    // Across a LARGE shrink retry, 401 may trigger only a single refresh for the whole fetch.
    let rot = json!({
        "access_token": "rot-once-sample",
        "refresh_token": "ref-2",
        "expires_at": 2_500_000_000_i64
    })
    .to_string();
    let (base, seen, server) = spawn_raw(4, move |idx, _, stream| {
        let raw = match idx {
            0 | 3 => {
                "HTTP/1.1 401 Unauthorized\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}"
                    .to_owned()
            }
            1 => format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{rot}",
                rot.len()
            ),
            _ => {
                "HTTP/1.1 200 OK\r\nContent-Length: 1048577\r\nConnection: close\r\n\r\n".to_owned()
            }
        };
        let _ = stream.write_all(raw.as_bytes());
    });
    seed_oauth(&base, "old-sample", "ref-1", Vec::new());
    let conn = Connection {
        url: base.clone(),
        token: "old-sample".into(),
        oauth: true,
        profile: "default".into(),
    };
    let err = fetch(&conn, "s-shrink", &[], &Kind::Tail, Vec::new())
        .err()
        .expect("expected 401 failure");
    server.join().unwrap();
    clear_runtime_record(&base);
    assert_eq!(err, "History access denied");
    let heads = seen.lock().unwrap();
    assert_eq!(heads.len(), 4);
    assert_eq!(
        heads
            .iter()
            .filter(|h| h.starts_with("POST /auth/native/refresh "))
            .count(),
        1
    );
    assert!(heads[3].contains("limit=60"));
    assert!(heads[3].to_ascii_lowercase().contains("rot-once-sample"));

    // If a sibling worker rotates the runtime record while our first GET is in flight,
    // reuse that fresh bearer without sending another POST /auth/native/refresh.
    let ok = json!({
        "session_id": "s-sib",
        "profile": "default",
        "messages": [{"id": 5, "role": "user", "content": "hi"}],
        "pagination": {"limit": 120, "order": "latest", "returned": 1, "has_more": false, "next_cursor": null}
    })
    .to_string();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base2 = format!("http://{}", listener.local_addr().unwrap());
    let base2_bg = base2.clone();
    let seen2 = Arc::new(Mutex::new(Vec::new()));
    let seen2_bg = Arc::clone(&seen2);
    let server2 = std::thread::spawn(move || {
        for idx in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let head = read_request_head(&mut stream);
            seen2_bg.lock().unwrap().push(head);
            if idx == 0 {
                seed_oauth(&base2_bg, "sibling-rotated-sample", "ref-sib", Vec::new());
                let _ = stream.write_all(
                    b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                );
            } else {
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ok}",
                    ok.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        }
    });
    seed_oauth(&base2, "stale-sample", "ref-old", Vec::new());
    let conn2 = Connection {
        url: base2.clone(),
        token: "stale-sample".into(),
        oauth: true,
        profile: "default".into(),
    };
    let page = fetch(&conn2, "s-sib", &[], &Kind::Tail, Vec::new()).unwrap();
    server2.join().unwrap();
    clear_runtime_record(&base2);
    assert_eq!(page.rows.len(), 1);
    let heads2 = seen2.lock().unwrap();
    assert_eq!(heads2.len(), 2);
    assert!(
        heads2
            .iter()
            .all(|h| !h.starts_with("POST /auth/native/refresh "))
    );
    assert!(
        heads2[1]
            .to_ascii_lowercase()
            .contains("sibling-rotated-sample")
    );
}

/// Runs one `get_async` that must fail, returning its error once the request
/// has given up. `limit` must stay well above connection setup time: building
/// an HTTP client alone takes over 60 ms on macOS, where it loads the system roots.
fn failed_get(base: &str, token: &str, oauth: bool, budget: u64, limit: Duration) -> &'static str {
    crate::http_proxy::cached_client(true).unwrap();
    let conn = Connection {
        url: base.to_owned(),
        token: token.into(),
        oauth,
        profile: "default".into(),
    };
    let url = Url::parse(&format!("{base}/api/sessions/s/messages")).unwrap();
    let started = Instant::now();
    let err = run_async(async move {
        let mut auth = AuthState::default();
        get_async(&conn, url, budget, None, started + limit, &mut auth).await
    })
    .unwrap_err();
    assert!(
        started.elapsed() < SERVER_WAIT / 2,
        "the deadline did not end the request"
    );
    err
}

#[test]
fn get_async_maps_send_and_chunk_timeouts_and_caps_streaming_body() {
    let limit = Duration::from_secs(1);

    // 1. Send timeout -> TIMED_OUT. The server stays silent until the read gives up.
    let (done, wait) = mpsc::channel::<()>();
    let (base, _, server) = spawn_raw(1, move |_, _, _| {
        let _ = wait.recv_timeout(SERVER_WAIT);
    });
    let err = failed_get(&base, "tok", false, 1024, limit);
    drop(done);
    server.join().unwrap();
    assert_eq!(err, TIMED_OUT);

    // 2. Chunk timeout -> TIMED_OUT.
    let (done, wait) = mpsc::channel::<()>();
    let (base, _, server) = spawn_raw(1, move |_, _, stream| {
        let _ = stream.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Length: 50\r\nConnection: close\r\n\r\n{\"a\":",
        );
        let _ = stream.flush();
        let _ = wait.recv_timeout(SERVER_WAIT);
    });
    let err = failed_get(&base, "tok", false, 1024, limit);
    drop(done);
    server.join().unwrap();
    assert_eq!(err, TIMED_OUT);

    // 3. Chunked response without Content-Length exceeding budget -> LARGE.
    let (base, _, server) = spawn_raw(1, |_, _, stream| {
        let chunk = "a".repeat(200);
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{chunk}\r\n0\r\n\r\n",
            chunk.len()
        );
    });
    let err = failed_get(&base, "tok", false, 100, SERVER_WAIT);
    server.join().unwrap();
    assert_eq!(err, LARGE);

    // 4. A token refresh after a 401 stays inside the same deadline instead of extending it.
    let (done, wait) = mpsc::channel::<()>();
    let (base, seen, server) = spawn_raw(2, move |idx, _, stream| {
        if idx == 0 {
            let _ = stream.write_all(
                b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
            );
        } else {
            let _ = wait.recv_timeout(SERVER_WAIT);
        }
    });
    seed_oauth(&base, "old-late-sample", "ref-late-0", Vec::new());
    let err = failed_get(&base, "old-late-sample", true, 1024, limit);
    drop(done);
    server.join().unwrap();
    clear_runtime_record(&base);
    assert_eq!(err, TIMED_OUT);
    let heads = seen.lock().unwrap();
    assert_eq!(heads.len(), 2);
    assert!(heads[1].starts_with("POST /auth/native/refresh "));
}

#[test]
fn around_saturates_offset_and_prefers_row_id_consistently() {
    let body = json!({
        "session_id": "s-around",
        "profile": "default",
        "messages": [{"id": 1, "row_id": 42, "role": "user", "content": "hi"}],
        "pagination": {
            "offset": u64::MAX,
            "returned": 1,
            "has_older": false,
            "has_newer": false
        }
    })
    .to_string();
    let (base, _, server) = spawn_seq(vec![("200 OK", body)]);
    let conn = Connection {
        url: base,
        token: "tok".into(),
        oauth: false,
        profile: "default".into(),
    };
    let page = fetch(&conn, "s-around", &[], &Kind::Around(42), Vec::new()).unwrap();
    server.join().unwrap();
    assert_eq!(page.end_offset, usize::MAX);
    assert_eq!(page.boundary_row_id, Some(42));
    assert!(page.ids.contains(&42));
    assert_eq!(page.rows[0].durable, Some(42));
    assert_eq!(page.rows[0].durable_id, Some(42));
}

#[test]
fn newer_paging_handles_omitted_has_more_without_looping() {
    let make_rows = |from: u64, to: u64| -> Value {
        Value::Array(
            (from..=to)
                .map(|id| json!({"id": id, "role": "user", "content": format!("m{id}")}))
                .collect(),
        )
    };
    let make_page = |offset: usize, rows: Value, extra_has_more: Option<bool>| -> String {
        let returned = rows.as_array().unwrap().len();
        let mut pagination = json!({
            "limit": 120,
            "offset": offset,
            "order": "oldest",
            "returned": returned,
        });
        if let Some(flag) = extra_has_more {
            pagination["has_more"] = json!(flag);
        }
        json!({
            "session_id": "s3",
            "profile": "default",
            "messages": rows,
            "pagination": pagination,
        })
        .to_string()
    };
    let (base, _, server) = spawn_seq(vec![
        ("200 OK", make_page(0, make_rows(1, 120), None)),
        ("200 OK", make_page(119, make_rows(120, 120), None)),
        ("200 OK", make_page(119, make_rows(120, 121), None)),
        ("200 OK", make_page(120, json!([]), Some(true))),
        ("200 OK", make_page(0, make_rows(1, 120), Some(false))),
    ]);
    let conn = Connection {
        url: base,
        token: "session-sample".into(),
        oauth: false,
        profile: "default".into(),
    };

    let newer = |offset, boundary_row_id| {
        fetch(
            &conn,
            "s3",
            &[],
            &Kind::Newer {
                offset,
                boundary_row_id,
            },
            Vec::new(),
        )
        .unwrap()
    };
    let full = newer(0, None);
    assert!(full.has_newer);
    assert_eq!(full.end_offset, 120);
    assert_eq!(full.boundary_row_id, Some(120));
    assert!(!newer(119, Some(120)).has_newer);
    let partial = newer(119, Some(120));
    assert!(!partial.has_newer);
    assert_eq!(partial.end_offset, 121);
    assert!(!newer(120, Some(120)).has_newer);
    assert!(!newer(0, None).has_newer);
    server.join().unwrap();
}

#[test]
fn fetch_strips_reserved_runtime_headers_and_rejects_foreign_detail_profile() {
    let ok = json!({
        "session_id": "s-hdr", "profile": "default", "messages": [],
        "pagination": {"limit": 120, "order": "latest", "returned": 0, "has_more": false, "next_cursor": null}
    })
    .to_string();
    let foreign_detail = json!({
        "session_id": "s-hdr", "profile": "default",
        "message": {"id": 7, "role": "tool", "profile": "other", "content": "secret"}
    })
    .to_string();
    let (base, seen, server) = spawn_seq(vec![("200 OK", ok), ("200 OK", foreign_detail)]);
    seed_oauth(
        &base,
        "fresh-bearer-sample",
        "ref",
        vec![
            ("X-Hermes-Session-Token".into(), "stale-sess".into()),
            ("Proxy-Authorization".into(), "Basic cHJveHk=".into()),
            ("X-Hermes-Profile".into(), "other".into()),
            ("X-Hermes-Connection-Id".into(), "conn-1".into()),
            ("X-Hermes-Gateway-Ticket".into(), "stale-ticket".into()),
            ("Keep-Alive".into(), "timeout=5".into()),
            ("Proxy-Authenticate".into(), "Basic".into()),
            ("TE".into(), "trailers".into()),
            ("Trailer".into(), "Expires".into()),
            ("Sec-Fetch-Site".into(), "cross-site".into()),
            ("CF-Access-Client-Id".into(), "cf-ok".into()),
        ],
    );
    let conn = Connection {
        url: base.clone(),
        token: "stale".into(),
        oauth: true,
        profile: "default".into(),
    };
    assert!(fetch(&conn, "s-hdr", &[], &Kind::Tail, Vec::new()).is_ok());
    assert_eq!(
        fetch(&conn, "s-hdr", &[], &Kind::Detail(7), Vec::new()).err(),
        Some("History belongs to another profile or session")
    );
    server.join().unwrap();
    clear_runtime_record(&base);
    let head = seen.lock().unwrap()[0].to_ascii_lowercase();
    for forbidden in [
        "x-hermes-session-token:",
        "proxy-authorization:",
        "x-hermes-profile:",
        "x-hermes-connection-id:",
        "x-hermes-gateway-ticket:",
        "stale-ticket",
        "keep-alive:",
        "proxy-authenticate:",
        "te:",
        "trailer:",
        "sec-fetch-site:",
    ] {
        assert!(!head.contains(forbidden), "leaked {forbidden} in {head}");
    }
    assert!(head.contains("cf-access-client-id: cf-ok\r\n"));
}

#[test]
fn endpoint_and_get_async_reject_bad_urls_and_non_graphic_tokens() {
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    silent.set_nonblocking(true).unwrap();
    let base = format!("http://{}", silent.local_addr().unwrap());

    for bad_url in [
        "http://127.0.0.1:8642\\evil",
        "https://host.invalid\\evil",
        "http://127.0.0.1:8642\r\n/api",
        "http://127.0.0.1:8642\t/api",
        "http://127.0.0.1:8642/a\x01b",
        "http://127.0.0.1:8642/a\x7fb",
        "http://127.0.0.1:8642/a\u{0085}b",
    ] {
        let conn = Connection {
            url: bad_url.into(),
            token: "good-tok".into(),
            oauth: false,
            profile: "default".into(),
        };
        assert_eq!(endpoint(&conn, "s1"), Err(INVALID), "accepted {bad_url:?}");
    }

    for oauth in [false, true] {
        for bad_tok in [
            "",
            "   ",
            "tok bad",
            "tok\tbad",
            "tok\r\nbad",
            "tok\x7f",
            "tok\u{00e9}",
        ] {
            let conn = Connection {
                url: base.clone(),
                token: bad_tok.into(),
                oauth,
                profile: "default".into(),
            };
            assert_eq!(
                endpoint(&conn, "s1"),
                Err(INVALID),
                "oauth={oauth} accepted {bad_tok:?}"
            );
            let url = Url::parse(&format!("{base}/api/sessions/s1/messages")).unwrap();
            let err = run_async(async move {
                let mut auth = AuthState::default();
                get_async(
                    &conn,
                    url,
                    1024,
                    None,
                    Instant::now() + Duration::from_secs(1),
                    &mut auth,
                )
                .await
            })
            .unwrap_err();
            assert_eq!(err, "History access denied", "oauth={oauth} {bad_tok:?}");
        }
    }
    assert!(matches!(
        silent.accept(),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock
    ));

    // Non-graphic cached bearer in AuthState is rejected before dialing or refreshing.
    let conn_cached = Connection {
        url: base.clone(),
        token: "valid-initial".into(),
        oauth: true,
        profile: "default".into(),
    };
    let url = Url::parse(&format!("{base}/api/sessions/s1/messages")).unwrap();
    let err = run_async(async move {
        let mut auth = AuthState {
            refreshed: true,
            bearer: Some("bad cached".into()),
        };
        get_async(
            &conn_cached,
            url,
            1024,
            None,
            Instant::now() + Duration::from_secs(1),
            &mut auth,
        )
        .await
    })
    .unwrap_err();
    assert_eq!(err, "History access denied");
    assert!(matches!(
        silent.accept(),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock
    ));

    // Non-graphic rotated bearer returned on 401 retry is ignored (no second GET).
    let rot_bad = json!({
        "access_token": "rot\tbad",
        "refresh_token": "ref-2",
        "expires_at": 2_500_000_000_i64
    })
    .to_string();
    let (base2, seen2, srv2) =
        spawn_seq(vec![("401 Unauthorized", "{}".into()), ("200 OK", rot_bad)]);
    seed_oauth(&base2, "old-valid", "ref-1", Vec::new());
    let conn2 = Connection {
        url: base2.clone(),
        token: "old-valid".into(),
        oauth: true,
        profile: "default".into(),
    };
    let err2 = fetch(&conn2, "s-rot", &[], &Kind::Tail, Vec::new())
        .err()
        .expect("expected 401 rejection");
    srv2.join().unwrap();
    clear_runtime_record(&base2);
    assert_eq!(err2, "History access denied");
    assert_eq!(seen2.lock().unwrap().len(), 2);
}

#[test]
fn fetch_tracks_hidden_prompt_boundaries_across_single_row_snapshots() {
    let body = json!({
        "session_id": "s-hid",
        "profile": "default",
        "messages": [
            {"id": 1, "role": "user", "content": "compare"},
            {"id": 2, "role": "assistant", "content": "ORIG"},
            {"id": 3, "role": "user", "display_kind": "hidden", "content": "[Heartbeat]\nCheck."},
            {"id": 4, "role": "user", "display_kind": "hidden", "content": "[System: continue.]"},
            {"id": 5, "role": "assistant", "content": null, "tool_calls": [{"id": "c2", "type": "function", "function": {"name": "terminal", "arguments": "{\"command\":\"ls\"}"}}]},
            {"id": 6, "role": "tool", "tool_call_id": "c2", "content": "ok"},
            {"id": 7, "role": "assistant", "content": "LATER"},
            {"id": 8, "role": "user", "display_kind": "hidden", "content": " [System: nudge]"},
            {"id": 9, "role": "assistant", "content": "SAME"},
            {"id": 10, "role": "user", "display_kind": "hidden", "content": "[Wake]"},
            {"id": 11, "role": "user", "content": "visible"},
            {"id": 12, "role": "assistant", "content": "NORM"},
            {"id": 13, "role": "user", "display_kind": "hidden", "content": "m", "display_metadata": {"model_only": true}},
            {"id": 14, "role": "assistant", "content": "PLAIN", "display_metadata": {"interrupted": true}},
            {"id": 15, "role": "user", "display_kind": "hidden", "content": "resume grant"},
            {"id": 16, "role": "assistant", "content": "CONT"},
            {"id": 17, "role": "user", "display_kind": "hidden", "content": "[Goal]"},
            {"id": 18, "role": "assistant", "reasoning": "plan", "content": "DONE"}
        ],
        "pagination": {"limit": 120, "order": "latest", "returned": 18, "has_more": false, "next_cursor": null}
    })
    .to_string();
    let (base, _, server) = spawn_seq(vec![("200 OK", body)]);
    let conn = Connection {
        url: base,
        token: "tok".into(),
        oauth: false,
        profile: "default".into(),
    };
    let page = fetch(&conn, "s-hid", &[], &Kind::Tail, Vec::new()).unwrap();
    server.join().unwrap();
    let got: String = page
        .rows
        .iter()
        .map(|r| format!("{}:{}", r.role, u8::from(r.after_hidden_prompt)))
        .collect::<Vec<_>>()
        .join(" ");
    let want = "user:0 assistant:0 tool:1 assistant:0 assistant:0 user:0 assistant:0 assistant:0 assistant:0 reasoning:1 assistant:0";
    assert_eq!(got, want);
}

#[cfg(unix)]
#[path = "tests_local.rs"]
mod local;

#[path = "tests_http_cap.rs"]
mod cap;
