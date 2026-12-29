use super::tests::{J, OK, U401, cli, scoped, spawn_json};
use super::{ProxyError, ProxyRequest};
use crate::credentials::{NativeTokenSet, StoredRecord, clear_runtime_record, sync_runtime_record};

fn bearer(tok: &str) -> String {
    format!("{}: {} {tok}\r\n", "authorization", "bearer")
}

fn seed(base: &str, acc: &str, headers: Vec<(String, String)>) {
    let mut rec = StoredRecord {
        headers,
        ..Default::default()
    };
    rec.oauth = Some(NativeTokenSet {
        access_token: acc.into(),
        refresh_token: "secret-ref".into(),
        expires_at: 2_500_000_000,
        provider: "nous".into(),
        user_id: "u1".into(),
        ..Default::default()
    });
    sync_runtime_record(base, &rec);
}

fn run_401(r: &[(&'static str, &'static str)], tok: &str, oauth: bool, want: &str) {
    let (base, cap) = spawn_json(r);
    seed(&base, tok, Vec::new());
    let mut req = ProxyRequest::default();
    (req.method, req.path) = ("GET".into(), "/api/status".into());
    let resp = cli(&base, tok, oauth).forward(&req).unwrap();
    clear_runtime_record(&base);
    assert_eq!((resp.status, resp.body.as_slice()), (401, want.as_bytes()));
    assert_eq!(cap.lock().unwrap().len(), r.len());
}

#[test]
fn forward_retries_once_after_oauth_401_refresh() {
    let rot = r#"{"access_token":"new-tok","refresh_token":"r2","expires_at":2500000000}"#;
    let (base, cap) = spawn_json(&[(U401, "{}"), (OK, rot), (OK, r#"{"ok":true}"#)]);
    let hdrs = vec![("Authorization".into(), format!("{} stale", "Bearer"))];
    seed(&base, "old-tok", hdrs);
    let req = ProxyRequest {
        method: "POST".into(),
        path: "/api/items".into(),
        content_type: Some(J.into()),
        profile: Some("work".into()),
        body: br#"{"item":"retry"}"#.to_vec(),
        ..Default::default()
    };
    let resp = cli(&base, "old-tok", true).forward(&req).unwrap();
    clear_runtime_record(&base);
    assert_eq!(
        (resp.status, resp.body.as_slice()),
        (200, &br#"{"ok":true}"#[..])
    );
    let seen = cap.lock().unwrap();
    assert_eq!(seen.len(), 3);
    let (h0, h2) = (
        seen[0].head.to_ascii_lowercase(),
        seen[2].head.to_ascii_lowercase(),
    );
    assert!(h0.contains(&bearer("old-tok")) && !h0.contains("stale"));
    assert!(seen[1].head.starts_with("POST /auth/native/refresh "));
    assert!(seen[2].head.starts_with("POST /api/items?profile=work "));
    assert!(h2.contains(&bearer("new-tok")) && !h2.contains("old-tok"));
    assert!(h2.contains("x-hermes-profile: work\r\n") && seen[2].body == r#"{"item":"retry"}"#);
}

#[test]
fn forward_stops_on_same_token_rejected_repeated_401_or_non_oauth() {
    let same = r#"{"access_token":"same","refresh_token":"r1","expires_at":2500000000}"#;
    let rot = r#"{"access_token":"rot","refresh_token":"r2","expires_at":2500000000}"#;
    run_401(&[(U401, "exp"), (OK, same)], "same", true, "exp");
    run_401(&[(U401, "exp"), (U401, "bad")], "old", true, "exp");
    run_401(
        &[(U401, "first"), (OK, rot), (U401, "again")],
        "old",
        true,
        "again",
    );
    run_401(&[(U401, "sess")], "sess", false, "sess");
    let (base, cap) = spawn_json(&[(U401, "{}"), (U401, "{}")]);
    seed(&base, "secret-acc", Vec::new());
    let err = cli(&base, "secret-acc", true).mint_ws_ticket().unwrap_err();
    clear_runtime_record(&base);
    assert_eq!(err, ProxyError::HttpStatus(401));
    assert!(!err.to_string().contains("secret-") && cap.lock().unwrap().len() == 2);
    let (b2, c2) = spawn_json(&[(U401, "{}"), (OK, rot), (OK, r#"{"ticket":"tkt_ok"}"#)]);
    seed(&b2, "old", Vec::new());
    let tkt = cli(&b2, "old", true).mint_scoped_ws_ticket(&scoped("transcribe-stream"));
    clear_runtime_record(&b2);
    assert_eq!(tkt.unwrap(), "tkt_ok");
    assert_eq!(c2.lock().unwrap().len(), 3);
}

#[test]
fn get_retries_on_reset_and_closed_keepalive_and_non_idempotent_never_do() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    // 1. GET succeeds after 2 immediate drops (closed/reset) on attempt 3.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_s = Arc::clone(&hits);
    let srv = std::thread::spawn(move || {
        for _ in 0..3 {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0u8; 512];
            let _ = s.read(&mut buf);
            let n = hits_s.fetch_add(1, Ordering::SeqCst);
            if n < 2 {
                drop(s);
            } else {
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}");
            }
        }
    });
    let get = ProxyRequest {
        method: "GET".into(),
        path: "/api/status".into(),
        ..Default::default()
    };
    let resp = cli(&base, "", false)
        .forward(&get)
        .expect("GET should retry resets");
    srv.join().unwrap();
    assert_eq!(resp.status, 200);
    assert_eq!(hits.load(Ordering::SeqCst), 3);

    // 2. GET stops after max 2 retries (3 total attempts) on persistent drops.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_s = Arc::clone(&hits);
    let srv = std::thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while std::time::Instant::now() < until {
            if let Ok((mut s, _)) = listener.accept() {
                let _ = s.set_nonblocking(false);
                let mut buf = [0u8; 512];
                let _ = s.read(&mut buf);
                hits_s.fetch_add(1, Ordering::SeqCst);
                drop(s);
            } else {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
    });
    let err = cli(&base, "", false).forward(&get);
    assert!(matches!(err, Err(ProxyError::Transport(_))), "{err:?}");
    srv.join().unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 3);

    // 3. POST / PUT / PATCH / DELETE never retry on drop after request arrives.
    for method in ["POST", "PUT", "PATCH", "DELETE"] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_s = Arc::clone(&hits);
        let srv = std::thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let until = std::time::Instant::now() + std::time::Duration::from_millis(500);
            while std::time::Instant::now() < until {
                if let Ok((mut s, _)) = listener.accept() {
                    let _ = s.set_nonblocking(false);
                    let mut buf = [0u8; 512];
                    let _ = s.read(&mut buf);
                    hits_s.fetch_add(1, Ordering::SeqCst);
                    drop(s);
                } else {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
        });
        let req = ProxyRequest {
            method: method.into(),
            path: "/api/items".into(),
            body: br#"{"x":1}"#.to_vec(),
            ..Default::default()
        };
        let err = cli(&base, "", false).forward(&req);
        assert!(
            matches!(err, Err(ProxyError::Transport(_))),
            "{method}: {err:?}"
        );
        srv.join().unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 1, "{method} must not retry");
    }

    // 4. Connection refused is classified distinctly and never retried.
    let dead = TcpListener::bind("127.0.0.1:0").unwrap();
    let dead_base = format!("http://{}", dead.local_addr().unwrap());
    drop(dead);
    let err = cli(&dead_base, "", false).forward(&get);
    assert_eq!(err, Err(ProxyError::Transport("proxy connection refused")));
    assert!(!super::is_retryable_transport_message(
        "proxy connection refused"
    ));
    assert!(super::is_retryable_transport_message(
        "proxy connection reset"
    ));
    assert!(super::is_retryable_transport_message(
        "proxy request timed out"
    ));
    assert!(super::is_retryable_transport_message(
        "failed reading response body"
    ));
    assert!(!super::is_retryable_transport_message(
        "proxy request failed"
    ));
    assert_eq!(
        super::retry::retry_delay(0),
        std::time::Duration::from_millis(200)
    );
    assert_eq!(
        super::retry::retry_delay(1),
        std::time::Duration::from_millis(400)
    );
    assert_eq!(
        super::retry::retry_delay(10),
        std::time::Duration::from_millis(2_000)
    );
}

#[test]
fn get_retries_on_mid_body_truncation_and_succeeds() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let srv = std::thread::spawn(move || {
        let (mut s1, _) = listener.accept().unwrap();
        let _ = s1.read(&mut [0u8; 512]);
        let _ = s1.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Length: 40\r\nConnection: close\r\n\r\n{\"part\":",
        );
        drop(s1);
        let (mut s2, _) = listener.accept().unwrap();
        let _ = s2.read(&mut [0u8; 512]);
        let _ = s2.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}",
        );
    });
    let get = ProxyRequest {
        method: "GET".into(),
        path: "/api/status".into(),
        ..Default::default()
    };
    let resp = cli(&base, "", false)
        .forward(&get)
        .expect("mid-body drop should retry GET");
    srv.join().unwrap();
    assert_eq!(resp.body, br#"{"ok":true}"#);
}

#[test]
fn stale_keepalive_retries_and_reset_idle_pools_opens_fresh_socket() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let accepts = Arc::new(AtomicUsize::new(0));
    let accepts_s = Arc::clone(&accepts);
    let srv = std::thread::spawn(move || {
        // Conn 1: serve request 1 with keep-alive, then immediately close (stale pooled socket).
        let (mut s1, _) = listener.accept().unwrap();
        accepts_s.fetch_add(1, Ordering::SeqCst);
        let _ = s1.read(&mut [0u8; 512]);
        let _ = s1.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: keep-alive\r\n\r\nfirst",
        );
        let _ = s1.flush();
        std::thread::sleep(std::time::Duration::from_millis(20));
        drop(s1);
        // Conn 2: serve request 2 (after retry on stale socket) with keep-alive and hold open.
        let (mut s2, _) = listener.accept().unwrap();
        accepts_s.fetch_add(1, Ordering::SeqCst);
        let _ = s2.read(&mut [0u8; 512]);
        let _ = s2.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: keep-alive\r\n\r\nsecond",
        );
        let _ = s2.flush();
        // Conn 3: after reset_idle_pools(), request 3 must arrive on a brand-new TCP socket.
        let (mut s3, _) = listener.accept().unwrap();
        accepts_s.fetch_add(1, Ordering::SeqCst);
        let _ = s3.read(&mut [0u8; 512]);
        let _ =
            s3.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nthird");
        drop(s2);
    });
    let get = |p: &str| ProxyRequest {
        method: "GET".into(),
        path: p.into(),
        ..Default::default()
    };
    let c = cli(&base, "", false);
    assert_eq!(c.forward(&get("/api/a")).unwrap().body, b"first");
    std::thread::sleep(std::time::Duration::from_millis(40));
    assert_eq!(c.forward(&get("/api/b")).unwrap().body, b"second");
    super::reset_idle_pools();
    assert_eq!(c.forward(&get("/api/c")).unwrap().body, b"third");
    srv.join().unwrap();
    assert_eq!(accepts.load(Ordering::SeqCst), 3);
}
