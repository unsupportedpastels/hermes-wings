use std::io::{Read as _, Write as _};
use std::net::TcpListener; // wings:loopback-only
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
    mpsc,
};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};
use wings_protocol::http_proxy::{HttpProxyClient, ProxyRequest};

use super::super::SettingsCache;
use super::{conn, connect};
use crate::upstream::GatewayPortalUpstream;

#[derive(Clone, Copy)]
enum WriteOutcome {
    Ok,
    Http500,
    DropSocket,
}

struct RaceServer {
    url: String,
    cfg_gets: Arc<AtomicUsize>,
    w_arr: mpsc::Receiver<()>,
    w_rel: mpsc::Sender<()>,
    g1_arr: mpsc::Receiver<()>,
    g1_rel: mpsc::Sender<()>,
}

fn race_server(outcome: WriteOutcome, old_ver: &'static str, new_ver: &'static str) -> RaceServer {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (w_arr_tx, w_arr_rx) = mpsc::channel();
    let (w_rel_tx, w_rel_rx) = mpsc::channel::<()>();
    let (g1_arr_tx, g1_arr_rx) = mpsc::channel();
    let (g1_rel_tx, g1_rel_rx) = mpsc::channel::<()>();
    let w_rel = Arc::new(Mutex::new(w_rel_rx));
    let g1_rel = Arc::new(Mutex::new(g1_rel_rx));
    let w_arr = Arc::new(Mutex::new(w_arr_tx));
    let g1_arr = Arc::new(Mutex::new(g1_arr_tx));
    let version = Arc::new(Mutex::new(old_ver));
    let cfg_gets = Arc::new(AtomicUsize::new(0));
    let cfg_gets_s = Arc::clone(&cfg_gets);

    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (w_rel, g1_rel) = (Arc::clone(&w_rel), Arc::clone(&g1_rel));
            let (w_arr, g1_arr) = (Arc::clone(&w_arr), Arc::clone(&g1_arr));
            let (version, cfg_gets) = (Arc::clone(&version), Arc::clone(&cfg_gets_s));
            thread::spawn(move || {
                let mut stream = stream;
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let head_end = loop {
                    let n = stream.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos + 4;
                    }
                };
                let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
                let len: usize = head
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                while buf.len() - head_end < len {
                    let n = stream.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let mut first = head.lines().next().unwrap_or("").split_whitespace();
                let method = first.next().unwrap_or("").to_owned();
                let path = first.next().unwrap_or("").split('?').next().unwrap_or("");
                let (status, body) = match (method.as_str(), path) {
                    ("PUT", "/api/config") => {
                        let _ = w_arr.lock().unwrap().send(());
                        let _ = w_rel.lock().unwrap().recv_timeout(Duration::from_secs(5));
                        // Simulate write committed before response or error.
                        *version.lock().unwrap() = new_ver;
                        match outcome {
                            WriteOutcome::Ok => (200, json!({ "ok": true })),
                            WriteOutcome::Http500 => {
                                (500, json!({ "detail": "failed after apply" }))
                            }
                            WriteOutcome::DropSocket => return,
                        }
                    }
                    ("GET", "/api/config") => {
                        let n = cfg_gets.fetch_add(1, Ordering::SeqCst) + 1;
                        let snap = *version.lock().unwrap();
                        if n == 1 {
                            let _ = g1_arr.lock().unwrap().send(());
                            let _ = g1_rel.lock().unwrap().recv_timeout(Duration::from_secs(5));
                        }
                        (200, json!({ "ver": snap }))
                    }
                    ("GET", "/api/config/schema") => {
                        let snap = *version.lock().unwrap();
                        (200, json!({ "schema_ver": snap }))
                    }
                    _ => (200, json!({})),
                };
                let bytes = serde_json::to_vec(&body).unwrap();
                let reason = if status == 200 { "OK" } else { "Error" };
                let resp = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    bytes.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.write_all(&bytes);
            });
        }
    });
    RaceServer {
        url,
        cfg_gets,
        w_arr: w_arr_rx,
        w_rel: w_rel_tx,
        g1_arr: g1_arr_rx,
        g1_rel: g1_rel_tx,
    }
}

fn req(method: &str, path: &str, body: &[u8]) -> ProxyRequest {
    ProxyRequest {
        method: method.to_owned(),
        path: path.to_owned(),
        body: body.to_vec(),
        ..Default::default()
    }
}

fn json_body(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap()
}

fn assert_write_race(own: bool, outcome: WriteOutcome) {
    crate::install_test_guards();
    let RaceServer {
        url,
        cfg_gets,
        w_arr,
        w_rel,
        g1_arr,
        g1_rel,
    } = race_server(outcome, "old", "new");
    let up = GatewayPortalUpstream::offline();
    let client = if own {
        connect(&up, &url, "t1", "default");
        up.http_client().unwrap()
    } else {
        connect(&up, "http://127.0.0.1:9", "t0", "default");
        HttpProxyClient::new(conn(&url, "t2", "default")).unwrap()
    };

    // Start blocked write.
    let (up_w, cl_w) = (up.clone(), client.clone());
    let write_h = thread::spawn(move || {
        up_w.send_api_request(&cl_w, own, "/api/config", req("PUT", "/api/config", b"{}"))
    });
    w_arr.recv_timeout(Duration::from_secs(4)).unwrap();

    // While write is blocked: populate schema and routing preview with "old",
    // and hold GET /api/config #1 in flight on "old".
    let s1 = up
        .send_api_request(
            &client,
            own,
            "/api/config/schema",
            req("GET", "/api/config/schema", &[]),
        )
        .unwrap();
    assert_eq!(json_body(&s1.body), json!({ "schema_ver": "old" }));
    let _ = up
        .send_api_request(
            &client,
            own,
            "/api/delegation/routing",
            req("GET", "/api/delegation/routing", &[]),
        )
        .unwrap();

    let (up_g1, cl_g1) = (up.clone(), client.clone());
    let g1_h = thread::spawn(move || {
        up_g1
            .send_api_request(&cl_g1, own, "/api/config", req("GET", "/api/config", &[]))
            .unwrap()
    });
    g1_arr.recv_timeout(Duration::from_secs(4)).unwrap();

    // Release write and wait for it to return (ok, 500, or transport error).
    w_rel.send(()).unwrap();
    let w_res = write_h.join().unwrap();
    match outcome {
        WriteOutcome::Ok => assert_eq!(w_res.unwrap().status, 200),
        WriteOutcome::Http500 => assert_eq!(w_res.unwrap().status, 500),
        WriteOutcome::DropSocket => assert!(w_res.is_err()),
    }
    if own {
        let cache: &SettingsCache = &up.settings_cache;
        assert!(cache.get_preview(None, None, "/api/config", None).is_none());
        assert!(
            cache
                .get_preview(None, None, "/api/delegation/routing", None)
                .is_none()
        );
    }

    // While GET #1 is STILL blocked with "old", GET #2 must hit the gateway and return "new".
    let (g2_tx, g2_rx) = mpsc::channel();
    let (up_g2, cl_g2) = (up.clone(), client.clone());
    thread::spawn(move || {
        let r = up_g2
            .send_api_request(&cl_g2, own, "/api/config", req("GET", "/api/config", &[]))
            .unwrap();
        let _ = g2_tx.send(json_body(&r.body));
    });
    let g2 = g2_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("second GET after write must not wait on or join pre-write in-flight GET");
    assert_eq!(g2, json!({ "ver": "new" }));
    assert_eq!(cfg_gets.load(Ordering::SeqCst), 2);

    // Schema must also hit the gateway and return "new" rather than the "old" read made during the write.
    let s2 = up
        .send_api_request(
            &client,
            own,
            "/api/config/schema",
            req("GET", "/api/config/schema", &[]),
        )
        .unwrap();
    assert_eq!(json_body(&s2.body), json!({ "schema_ver": "new" }));

    // Release stale GET #1; its late return must not overwrite preview with "old".
    g1_rel.send(()).unwrap();
    assert_eq!(
        json_body(&g1_h.join().unwrap().body),
        json!({ "ver": "old" })
    );
    if own {
        assert_eq!(
            up.settings_cache
                .get_preview(None, None, "/api/config", None),
            Some(json!({ "ver": "new" }))
        );
    }
}

#[test]
fn own_write_invalidates_reads_started_during_write() {
    assert_write_race(true, WriteOutcome::Ok);
}

#[test]
fn own_failed_write_invalidates_reads_started_during_write() {
    assert_write_race(true, WriteOutcome::Http500);
}

#[test]
fn own_dropped_write_invalidates_reads_started_during_write() {
    assert_write_race(true, WriteOutcome::DropSocket);
}

#[test]
fn other_connection_does_not_join_read_across_write() {
    assert_write_race(false, WriteOutcome::Ok);
}

#[test]
fn other_connection_does_not_join_read_across_failed_write() {
    assert_write_race(false, WriteOutcome::Http500);
}
