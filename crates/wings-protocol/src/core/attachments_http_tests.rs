use super::super::*;
use crate::api::{Command, Connection, Event};
use crate::core::Phase;
use crate::core::chat::Chat;
use crate::http_proxy::max_request_body_bytes;
use serde_json::json;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

fn make_local(name: &str, data: &[u8]) -> Local {
    Local::read(
        Attachment::Bytes {
            name: name.into(),
            data: data.to_vec(),
        },
        25,
    )
    .unwrap()
}

fn read_http_request(stream: &mut std::net::TcpStream) -> Option<(String, Vec<u8>)> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let head_end;
    loop {
        let n = stream.read(&mut tmp).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            head_end = pos + 4;
            break;
        }
    }
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let cl: usize = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse().ok())
                .flatten()
        })
        .unwrap_or(0);
    while buf.len() - head_end < cl {
        let n = stream.read(&mut tmp).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    Some((head, buf[head_end..head_end + cl].to_vec()))
}

fn canonical_client(url: &str, modern: bool) -> (Client, mpsc::UnboundedReceiver<Command>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    c.reader.modern = modern;
    c.connection = Some(Connection {
        url: url.into(),
        token: "tok-test".into(),
        oauth: false,
        profile: "default".into(),
    });
    c.chat = Chat::snapshot(&json!({
        "session_id": "s1",
        "subscription_id": "sub",
        "revision": 1,
        "execution_generation": 1,
        "messages": []
    }));
    (c, rx)
}

fn poll_until(c: &mut Client, timeout: Duration, pred: impl Fn(&Client) -> bool) {
    let start = Instant::now();
    while start.elapsed() < timeout {
        c.poll_files();
        if pred(c) {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    c.poll_files();
    assert!(pred(c), "condition not met within {timeout:?}");
}

#[test]
fn http_proxy_body_caps_cover_chat_image_and_media_uploads() {
    // 25 MiB base64 + 64 KiB framing (matches hermes_cli/web_upload_limit.py:21)
    assert_eq!(max_request_body_bytes("/api/chat/image-upload"), 35_018_072);
    // 64 MiB base64 + 64 KiB framing (matches hermes_cli/web_upload_limit.py:26)
    assert_eq!(max_request_body_bytes("/api/chat/media-upload"), 89_544_024);
}

#[test]
fn canonical_image_and_media_use_http_upload_not_ws() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_srv = Arc::clone(&seen);
    let srv = std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut s, _) = listener.accept().unwrap();
            let (head, body) = read_http_request(&mut s).unwrap();
            let req_line = head.lines().next().unwrap().to_owned();
            let val: Value = serde_json::from_slice(&body).unwrap();
            seen_srv.lock().unwrap().push((req_line.clone(), val));
            let resp = if req_line.contains("/api/chat/image-upload") {
                r#"{"ok":true,"path":"/srv/img/pic.png","mime_type":"image/png"}"#
            } else {
                r#"{"ok":true,"path":"/srv/img/clip.mp4","mime_type":"video/mp4"}"#
            };
            let raw = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp}",
                resp.len()
            );
            let _ = s.write_all(raw.as_bytes());
        }
    });

    let (mut c, mut rx) = canonical_client(&base, true);
    c.files.set_local(vec![
        make_local("pic.png", b"\x89PNG\r\n\x1a\n"),
        make_local("clip.mp4", b"ftypisom"),
    ]);
    c.preupload_pending();
    assert!(
        rx.try_recv().is_err(),
        "canonical image/media must use HTTP POST, not WS attach_bytes"
    );
    poll_until(&mut c, Duration::from_secs(5), |c| {
        c.files.items().iter().all(|f| f.prepared.is_some())
    });
    assert!(rx.try_recv().is_err());

    c.draft = "see both".into();
    assert!(c.send_checked());
    match rx.try_recv().expect("expected prompt.submit") {
        Command::Rpc { method, params, .. } => {
            assert_eq!(method, "prompt.submit");
            assert_eq!(
                params["attachments"],
                json!([
                    {"path": "/srv/img/pic.png", "mime": "image/png"},
                    {"path": "/srv/img/clip.mp4", "mime": "video/mp4"}
                ])
            );
        }
        _ => panic!("expected Rpc"),
    }
    srv.join().unwrap();
    let reqs = seen.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    assert!(reqs.iter().any(|(l, v)| {
        l.starts_with("POST /api/chat/image-upload?profile=default ")
            && v["filename"] == "pic.png"
            && v["data_url"]
                .as_str()
                .is_some_and(|u| u.starts_with("data:image/png;base64,"))
    }));
    assert!(reqs.iter().any(|(l, v)| {
        l.starts_with("POST /api/chat/media-upload?profile=default ")
            && v["filename"] == "clip.mp4"
            && v["data_url"]
                .as_str()
                .is_some_and(|u| u.starts_with("data:video/mp4;base64,"))
    }));
}

#[test]
fn canonical_404_falls_back_to_ws_and_caches_per_binding() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_srv = Arc::clone(&hits);
    let srv = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let _ = read_http_request(&mut s);
        hits_srv.fetch_add(1, Ordering::SeqCst);
        let body = r#"{"detail":"Not Found"}"#;
        let raw = format!(
            "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = s.write_all(raw.as_bytes());
    });

    let (mut c, mut rx) = canonical_client(&base, true);
    c.files
        .set_local(vec![make_local("a.png", b"\x89PNG\r\n\x1a\n")]);
    c.preupload_pending();
    // Send while HTTP pre-upload is running; fallback WS RPC must inherit the wait without duplicating.
    c.draft = "hi".into();
    assert!(c.send_checked());
    let start = Instant::now();
    let ws_id = loop {
        c.poll_files();
        if let Ok(Command::Rpc { id, method, .. }) = rx.try_recv() {
            assert_eq!(method, "image.attach_bytes");
            break id;
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "expected WS fallback"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!(rx.try_recv().is_err(), "no duplicate WS fallback");
    c.event(Event::Result {
        id: ws_id,
        result: Ok(
            json!({"attached": true, "session_id": "s1", "path": "/ws/a.png", "mime": "image/png"}),
        ),
    });
    match rx.try_recv().expect("expected prompt.submit") {
        Command::Rpc { method, .. } => assert_eq!(method, "prompt.submit"),
        _ => panic!("expected Rpc"),
    }
    srv.join().unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // Second image on same binding skips HTTP and goes straight to WS.
    c.chat.busy = false;
    c.files
        .set_local(vec![make_local("b.png", b"\x89PNG\r\n\x1a\n")]);
    c.preupload_pending();
    match rx.try_recv().expect("expected cached WS fallback") {
        Command::Rpc { method, .. } => assert_eq!(method, "image.attach_bytes"),
        _ => panic!("expected Rpc"),
    }
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[test]
fn canonical_404_profile_deleted_does_not_fall_back_to_ws() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let srv = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let _ = read_http_request(&mut s);
        let body = r#"{"detail":"Profile was deleted during upload"}"#;
        let raw = format!(
            "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = s.write_all(raw.as_bytes());
    });
    let (mut c, mut rx) = canonical_client(&base, true);
    c.files
        .set_local(vec![make_local("gone.png", b"\x89PNG\r\n\x1a\n")]);
    c.preupload_pending();
    poll_until(&mut c, Duration::from_secs(5), |c| {
        c.files.items()[0].upload_error.is_some()
    });
    assert!(
        rx.try_recv().is_err(),
        "deleted profile must not fall back to WS"
    );
    assert!(
        c.files.items()[0]
            .upload_error
            .as_deref()
            .unwrap()
            .contains("Profile was deleted")
    );
    srv.join().unwrap();
}

#[test]
fn legacy_gateway_and_general_files_stay_on_ws() {
    // Legacy gateway: image goes to WS even with HTTP URL set.
    let (mut c, mut rx) = canonical_client("http://127.0.0.1:1", false);
    c.files
        .set_local(vec![make_local("a.png", b"\x89PNG\r\n\x1a\n")]);
    c.preupload_pending();
    match rx.try_recv().expect("legacy image should use WS") {
        Command::Rpc { method, .. } => assert_eq!(method, "image.attach_bytes"),
        _ => panic!("expected Rpc"),
    }

    // Canonical gateway: general file stays on WS file.attach (matching Desktop pin).
    let (mut c, mut rx) = canonical_client("http://127.0.0.1:1", true);
    c.files.set_local(vec![make_local("notes.txt", b"hi")]);
    c.preupload_pending();
    match rx.try_recv().expect("canonical file should use WS") {
        Command::Rpc { method, .. } => assert_eq!(method, "file.attach"),
        _ => panic!("expected Rpc"),
    }
}

#[test]
fn removing_file_during_http_preupload_aborts_request() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (closed_tx, closed_rx) = std::sync::mpsc::channel();
    let srv = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let _ = read_http_request(&mut s);
        let _ = started_tx.send(());
        let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
        let mut b = [0u8; 16];
        let closed = matches!(s.read(&mut b), Ok(0) | Err(_));
        let _ = closed_tx.send(closed);
    });

    let (mut c, mut rx) = canonical_client(&base, true);
    c.files
        .set_local(vec![make_local("slow.png", b"\x89PNG\r\n\x1a\n")]);
    c.preupload_pending();
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();

    c.remove_file(0);
    assert!(c.files.items().is_empty());
    assert!(
        closed_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        "server should see aborted HTTP upload socket"
    );
    c.poll_files();
    assert!(c.files.items().is_empty() && rx.try_recv().is_err());
    srv.join().unwrap();
}

#[test]
fn interrupted_http_post_never_replays_a_joined_send() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (mut c, mut rx) = canonical_client(&base, true);
    let data = b"\x89PNG\r\n\x1a\n";
    c.files.set_local(vec![make_local("wait.png", data)]);
    c.preupload_pending();
    let (mut s, _) = listener.accept().unwrap();
    let _ = read_http_request(&mut s).expect("first POST");
    c.draft = "with image".into();
    assert!(c.send_checked());
    // Gateway may already have stored the file but its reply was lost.
    drop(s);
    let until = Instant::now() + Duration::from_secs(10);
    while !c.drain_http_uploads() {
        assert!(Instant::now() < until, "missing upload outcome");
        std::thread::yield_now();
    }
    assert!(!c.files.uploading(), "started a second upload");
    assert_eq!(c.draft, "with image");
    assert_eq!(c.files.items()[0].bytes(), data);
    assert!(c.error.contains("wait.png"));
    assert!(rx.try_recv().is_err());
}

#[test]
fn send_while_http_preupload_running_waits_and_posts_once() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let srv = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let _ = read_http_request(&mut s);
        let _ = started_tx.send(());
        let _ = release_rx.recv_timeout(Duration::from_secs(5));
        let body = r#"{"ok":true,"path":"/srv/img/wait.png","mime_type":"image/png"}"#;
        let raw = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = s.write_all(raw.as_bytes());
    });

    let (mut c, mut rx) = canonical_client(&base, true);
    c.files
        .set_local(vec![make_local("wait.png", b"\x89PNG\r\n\x1a\n")]);
    c.preupload_pending();
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();

    c.draft = "go".into();
    assert!(c.send_checked());
    assert!(c.files.is_sending());
    assert!(
        rx.try_recv().is_err(),
        "must wait for running HTTP pre-upload"
    );

    let _ = release_tx.send(());
    poll_until(&mut c, Duration::from_secs(5), |c| !c.files.is_sending());
    match rx.try_recv().expect("expected prompt.submit") {
        Command::Rpc { method, params, .. } => {
            assert_eq!(method, "prompt.submit");
            assert_eq!(
                params["attachments"],
                json!([{"path": "/srv/img/wait.png", "mime": "image/png"}])
            );
        }
        _ => panic!("expected Rpc"),
    }
    assert!(rx.try_recv().is_err());
    srv.join().unwrap();
}
