//! Integration tests for `reqwest` `gzip` decompression in `HttpProxyClient`:
//! 1. Gzip list response decoded and cached.
//! 2. `304 Not Modified` after a gzip `200 OK` (including weak `ETag`).
//! 3. Oversized decompressed body rejected (small compressed payload expanding past cap).
//! 4. `Range` / `206` download, audio, and file-stream routes left untouched.
//! 5. Webview-proxied (`forward_passthrough`) gzip body readable with no stale encoding/length.
//! 6. Server without gzip still works.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command as ProcCmd, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use wings_protocol::api::Connection;
use wings_protocol::http_proxy::{HttpProxyClient, ProxyError, ProxyRequest};

fn gzip_bytes(raw: &[u8]) -> Vec<u8> {
    let mut child = ProcCmd::new("python3")
        .args([
            "-c",
            "import gzip,sys; sys.stdout.buffer.write(gzip.compress(sys.stdin.buffer.read(), compresslevel=9, mtime=0))",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn python3 gzip");
    child.stdin.take().unwrap().write_all(raw).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "gzip helper failed");
    out.stdout
}

struct Captured {
    headers: Vec<(String, String)>,
}

impl Captured {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

fn spawn_raw(
    count: usize,
    handler: impl Fn(usize, &Captured, &mut std::net::TcpStream) + Send + Sync + 'static,
) -> (String, thread::JoinHandle<Vec<Captured>>) {
    let ln = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}", ln.local_addr().unwrap());
    let handler = Arc::new(handler);
    let log = Arc::new(Mutex::new(Vec::new()));
    let log_out = Arc::clone(&log);
    let handle = thread::spawn(move || {
        for idx in 0..count {
            let (mut s, _) = ln.accept().expect("accept");
            let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
            let (mut raw, mut buf) = (Vec::new(), [0u8; 4096]);
            while !raw.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = s.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
            }
            let end = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap_or(0);
            let head = String::from_utf8_lossy(&raw[..end]);
            let headers = head
                .split("\r\n")
                .skip(1)
                .filter_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    Some((k.trim().to_ascii_lowercase(), v.trim().to_owned()))
                })
                .collect();
            let cap = Captured { headers };
            handler(idx, &cap, &mut s);
            let _ = s.flush();
            log_out.lock().unwrap().push(cap);
        }
        Arc::try_unwrap(log_out).ok().unwrap().into_inner().unwrap()
    });
    (url, handle)
}

fn write_resp(s: &mut std::net::TcpStream, status: &str, headers: &[(&str, &str)], body: &[u8]) {
    let mut out = format!("HTTP/1.1 {status}\r\nConnection: close\r\n");
    for (k, v) in headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    if !status.starts_with("304") {
        out.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    out.push_str("\r\n");
    let _ = s.write_all(out.as_bytes());
    let _ = s.write_all(body);
}

fn client_for(url: &str, tok: &str) -> HttpProxyClient {
    HttpProxyClient::new(Connection {
        url: url.to_owned(),
        token: tok.to_owned(),
        ..Default::default()
    })
    .unwrap()
}

fn get(path: &str) -> ProxyRequest {
    ProxyRequest {
        method: "GET".into(),
        path: path.into(),
        ..Default::default()
    }
}

#[test]
fn gzip_list_decoded_cached_and_304_with_weak_etag() {
    let plain = format!(
        r#"{{"sessions":[{}]}}"#,
        (0..40)
            .map(|i| format!(r#"{{"id":"s-{i}","title":"Synthetic item {i}"}}"#))
            .collect::<Vec<_>>()
            .join(",")
    );
    let gz = gzip_bytes(plain.as_bytes());
    assert!(gz.len() < plain.len() / 2);
    let gz_c = gz.clone();
    let (url, srv) = spawn_raw(2, move |idx, req, s| {
        if idx == 0 {
            assert!(
                req.header("accept-encoding")
                    .is_some_and(|v| v.contains("gzip"))
            );
            write_resp(
                s,
                "200 OK",
                &[
                    ("Content-Type", "application/json; charset=utf-8"),
                    ("Content-Encoding", "gzip"),
                    ("Vary", "Accept-Encoding"),
                    ("ETag", "W/\"gz-list-1\""),
                ],
                &gz_c,
            );
        } else {
            assert_eq!(req.header("if-none-match"), Some("W/\"gz-list-1\""));
            write_resp(
                s,
                "304 Not Modified",
                &[("ETag", "W/\"gz-list-1\""), ("Vary", "Accept-Encoding")],
                b"",
            );
        }
    });
    let http = client_for(&url, "tok-gz-1");
    let r1 = http.forward_conditional(&get("/api/sessions")).unwrap();
    assert!(!r1.not_modified);
    assert_eq!(r1.response.status, 200);
    assert_eq!(r1.response.body, plain.as_bytes());
    assert!(
        !r1.response
            .extra_headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("content-encoding")
                || k.eq_ignore_ascii_case("content-length"))
    );

    let r2 = http.forward_conditional(&get("/api/sessions")).unwrap();
    assert!(r2.not_modified);
    assert_eq!(r2.response.status, 200);
    assert_eq!(r2.response.body, plain.as_bytes());
    let seen = srv.join().unwrap();
    assert_eq!(seen.len(), 2);
}

#[tokio::test]
async fn oversized_decompressed_gzip_body_is_rejected() {
    // ~256 KiB of zeros compresses to < 400 bytes, well under the 8 KiB response cap.
    let expanded = vec![b'A'; 256 * 1024];
    let gz = gzip_bytes(&expanded);
    assert!(gz.len() < 1024);
    let gz_c = gz.clone();
    let (url, srv) = spawn_raw(1, move |_, _, s| {
        write_resp(
            s,
            "200 OK",
            &[
                ("Content-Type", "application/json"),
                ("Content-Encoding", "gzip"),
            ],
            &gz_c,
        );
    });
    let http = client_for(&url, "tok-gz-bomb");
    let err = http
        .forward_async_with_limit(&get("/api/sessions"), 8 * 1024)
        .await
        .expect_err("must reject gzip payload expanding beyond cap");
    assert!(
        matches!(err, ProxyError::InvalidResponse("response body too large")),
        "unexpected error: {err:?}"
    );
    let _ = srv.join().unwrap();
}

/// Every route of the gateway that answers with a file, a media stream or an export.
#[test]
fn file_routes_never_ask_for_gzip() {
    const FILES: [&str; 11] = [
        "/api/files/download",
        "/api/files/stream",
        "/api/fs/download",
        "/api/media",
        "/api/media/proxy",
        "/api/ops/backup/download",
        "/api/profiles/default/export/download",
        "/api/sessions/s1/export",
        "/api/plugins/kanban/attachments/7",
        "/api/relay/remote-1/api/files/download",
        "/api/relay/remote-1/api/media",
    ];
    const JSON: [&str; 3] = [
        "/api/sessions",
        "/api/sessions/s1/messages",
        "/api/relay/remote-1/api/sessions",
    ];
    let (url, srv) = spawn_raw(FILES.len() + JSON.len(), move |idx, req, s| {
        let raw = idx < FILES.len();
        assert_eq!(
            req.header("accept-encoding").is_none(),
            raw,
            "request {idx}"
        );
        write_resp(s, "200 OK", &[("Content-Type", "application/json")], b"{}");
    });
    let http = client_for(&url, "tok-files");
    for path in FILES.iter().chain(&JSON) {
        assert_eq!(http.forward(&get(path)).unwrap().status, 200, "{path}");
    }
    let _ = srv.join().unwrap();
}

#[test]
fn range_206_stream_and_audio_downloads_stay_untouched() {
    let raw_slice = b"RAW-BYTES-0123456789";
    let gz_fake = gzip_bytes(b"MUST-NOT-DECOMPRESS");
    let gz_c = gz_fake.clone();
    let (url, srv) = spawn_raw(3, move |idx, req, s| {
        assert_eq!(
            req.header("accept-encoding"),
            None,
            "raw transfer {idx} must not request gzip"
        );
        match idx {
            0 => {
                assert_eq!(req.header("range"), Some("bytes=0-19"));
                write_resp(
                    s,
                    "206 Partial Content",
                    &[
                        ("Content-Type", "application/octet-stream"),
                        ("Content-Range", "bytes 0-19/100"),
                        ("Accept-Ranges", "bytes"),
                    ],
                    raw_slice,
                );
            }
            1 => {
                // Even if an upstream sets Content-Encoding: gzip on a 206, no_gzip keeps raw bytes.
                write_resp(
                    s,
                    "206 Partial Content",
                    &[
                        ("Content-Type", "application/octet-stream"),
                        ("Content-Encoding", "gzip"),
                        ("Content-Range", "bytes 0-38/39"),
                    ],
                    &gz_c,
                );
            }
            _ => {
                write_resp(s, "200 OK", &[("Content-Type", "audio/mpeg")], raw_slice);
            }
        }
    });
    let http = client_for(&url, "tok-raw");
    let mut r_req = get("/api/blob");
    r_req.extra_headers = vec![("Range".into(), "bytes=0-19".into())];
    let r1 = http.forward(&r_req).unwrap();
    assert_eq!(r1.status, 206);
    assert_eq!(r1.body, raw_slice);

    let r2 = http.forward(&r_req).unwrap();
    assert_eq!(r2.status, 206);
    assert_eq!(r2.body, gz_fake);

    let r3 = http.forward(&get("/api/audio/clip.mp3")).unwrap();
    assert_eq!(r3.status, 200);
    assert_eq!(r3.body, raw_slice);
    let _ = srv.join().unwrap();
}

#[test]
fn webview_passthrough_gzip_body_is_readable_without_stale_headers() {
    let plain = br#"{"ok":true,"items":[1,2,3,4,5,6,7,8,9,10]}"#;
    let gz = gzip_bytes(plain);
    let gz_c = gz.clone();
    let (url, srv) = spawn_raw(2, move |idx, req, s| {
        if idx == 0 {
            write_resp(
                s,
                "200 OK",
                &[
                    ("Content-Type", "application/json"),
                    ("Content-Encoding", "gzip"),
                    ("ETag", "\"wv-gz-1\""),
                ],
                &gz_c,
            );
        } else {
            assert_eq!(req.header("if-none-match"), Some("\"wv-gz-1\""));
            write_resp(s, "304 Not Modified", &[("ETag", "\"wv-gz-1\"")], b"");
        }
    });
    let http = client_for(&url, "tok-wv-gz");
    let r1 = http.forward_passthrough(&get("/api/sessions")).unwrap();
    assert_eq!(r1.status, 200);
    assert_eq!(r1.body, plain);
    assert!(
        !r1.extra_headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("content-encoding")
                || k.eq_ignore_ascii_case("content-length"))
    );
    assert!(
        r1.extra_headers
            .iter()
            .any(|(k, v)| k == "etag" && v == "\"wv-gz-1\"")
    );

    let mut cond = get("/api/sessions");
    cond.extra_headers = vec![("If-None-Match".into(), "\"wv-gz-1\"".into())];
    let r2 = http.forward_passthrough(&cond).unwrap();
    assert_eq!(r2.status, 304);
    assert!(r2.body.is_empty());
    let _ = srv.join().unwrap();
}

#[test]
fn plain_server_without_gzip_still_works() {
    let plain = br#"{"status":"ok","plain":true}"#;
    let (url, srv) = spawn_raw(1, move |_, _, s| {
        write_resp(
            s,
            "200 OK",
            &[("Content-Type", "application/json"), ("ETag", "\"p-1\"")],
            plain,
        );
    });
    let http = client_for(&url, "tok-plain");
    let r = http.forward(&get("/api/status")).unwrap();
    assert_eq!(r.status, 200);
    assert_eq!(r.body, plain);
    let _ = srv.join().unwrap();
}
