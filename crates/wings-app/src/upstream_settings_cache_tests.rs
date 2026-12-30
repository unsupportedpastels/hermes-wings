use std::collections::HashMap;
use std::io::{Read as _, Write as _};
use std::net::TcpListener; // wings:loopback-only
use std::sync::{
    Arc, Barrier, Mutex,
    atomic::{AtomicUsize, Ordering},
    mpsc,
};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use wings_protocol::api::Connection;
use wings_protocol::http_proxy::connection_identity_digest;
use wings_webview::embed::PortalUpstream as _;

use super::{MAX_ENTRY_BYTES, MAX_TOTAL_BYTES};
use crate::upstream::GatewayPortalUpstream;

struct Req {
    method: String,
    target: String,
    profile: String,
}

type Responder = Arc<dyn Fn(Req) -> (u16, String, Vec<u8>) + Send + Sync>;

fn start_server(handler: Responder) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let handler = Arc::clone(&handler);
            thread::spawn(move || {
                let mut stream = stream;
                let mut head = Vec::new();
                let mut buf = [0u8; 2048];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buf) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => head.extend_from_slice(&buf[..n]),
                    }
                }
                let text = String::from_utf8_lossy(&head);
                let mut lines = text.lines();
                let first = lines.next().unwrap_or("");
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or("GET").to_owned();
                let target = parts.next().unwrap_or("/").to_owned();
                let (mut profile, mut content_len) = (String::new(), 0usize);
                for line in lines {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.eq_ignore_ascii_case("x-hermes-profile") {
                            profile = v.trim().to_owned();
                        } else if k.eq_ignore_ascii_case("content-length") {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                let header_end = head
                    .windows(4)
                    .position(|w| w == b"\r\n\r\n")
                    .map_or(head.len(), |i| i + 4);
                let mut have = head.len().saturating_sub(header_end);
                while have < content_len {
                    match stream.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => have += n,
                    }
                }
                let (status, extra_headers, body) = handler(Req {
                    method,
                    target,
                    profile,
                });
                let reason = match status {
                    200 => "OK",
                    404 => "Not Found",
                    503 => "Service Unavailable",
                    _ => "Error",
                };
                let resp = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{extra_headers}Connection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.write_all(&body);
            });
        }
    });
    url
}

fn conn(url: &str, token: &str, profile: &str) -> Connection {
    Connection {
        url: url.to_owned(),
        token: token.to_owned(),
        profile: profile.to_owned(),
        oauth: false,
    }
}

fn connect(up: &GatewayPortalUpstream, url: &str, token: &str, profile: &str) {
    up.set_connection(Some(conn(url, token, profile)));
}

fn ok_json(v: Value) -> (u16, String, Vec<u8>) {
    (200, String::new(), serde_json::to_vec(&v).unwrap())
}

#[test]
fn parallel_start_for_subagents_route_and_join_singleflight() {
    crate::install_test_guards();
    let counts: Arc<Mutex<HashMap<String, usize>>> = Arc::default();
    let barrier = Arc::new(Barrier::new(4));
    let (arrived_tx, arrived_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let (counts_s, barrier_s, rel_s) = (
        Arc::clone(&counts),
        Arc::clone(&barrier),
        Arc::clone(&release_rx),
    );
    let url = start_server(Arc::new(move |req| {
        let base = req.target.split('?').next().unwrap_or("").to_owned();
        let n = {
            let mut m = counts_s.lock().unwrap();
            let e = m.entry(base).or_default();
            *e += 1;
            *e
        };
        if n == 1 {
            // All 4 distinct routes must arrive concurrently or this blocks until timeout.
            if barrier_s.wait().is_leader() {
                let _ = arrived_tx.send(());
            }
            let _ = rel_s.lock().unwrap().recv_timeout(Duration::from_secs(4));
        }
        ok_json(json!({ "target": req.target }))
    }));

    let up = GatewayPortalUpstream::offline();
    connect(&up, &url, "t1", "default");
    up.settings_cache.begin_visit();
    up.prefetch_settings_route(
        "/settings?tab=config:model&page=delegation",
        "default",
        "local",
    );
    arrived_rx
        .recv_timeout(Duration::from_secs(4))
        .expect("all 4 subagent requests must start in parallel");

    // Join all 4 while prefetch is still in flight; none may start a duplicate HTTP request.
    let calls: &[(&str, Option<&str>)] = &[
        ("/api/config/schema", None),
        ("/api/config", None),
        ("/api/delegation/routing", None),
        ("/api/model/options", Some("explicit_only=1")),
    ];
    let joiners: Vec<_> = calls
        .iter()
        .map(|&(path, query)| {
            let u = up.clone();
            thread::spawn(move || u.api_request("GET", path, query, &[], &[]).unwrap().status)
        })
        .collect();
    thread::sleep(Duration::from_millis(40));
    for _ in 0..4 {
        let _ = release_tx.send(());
    }
    for j in joiners {
        assert_eq!(j.join().unwrap(), 200);
    }

    let map = counts.lock().unwrap();
    for t in [
        "/api/config/schema",
        "/api/config",
        "/api/delegation/routing",
        "/api/model/options",
    ] {
        assert_eq!(
            map.get(t).copied().unwrap_or(0),
            1,
            "expected 1 hit for {t}: {map:?}"
        );
    }
}

#[test]
fn second_visit_returns_cached_schema_and_models_immediately_and_refreshes() {
    crate::install_test_guards();
    let schema_hits = Arc::new(AtomicUsize::new(0));
    let model_hits = Arc::new(AtomicUsize::new(0));
    let (gate_tx, gate_rx) = mpsc::channel::<()>();
    let gate_rx = Arc::new(Mutex::new(gate_rx));
    let (sh, mh, gr) = (
        Arc::clone(&schema_hits),
        Arc::clone(&model_hits),
        Arc::clone(&gate_rx),
    );
    let url = start_server(Arc::new(move |req| match req.target.as_str() {
        "/api/config/schema" => {
            let n = sh.fetch_add(1, Ordering::SeqCst) + 1;
            if n == 2 {
                let _ = gr.lock().unwrap().recv_timeout(Duration::from_secs(4));
                return ok_json(json!({ "v": 2 }));
            }
            ok_json(json!({ "v": 1 }))
        }
        "/api/model/options?explicit_only=1" => {
            let n = mh.fetch_add(1, Ordering::SeqCst) + 1;
            if n == 2 {
                thread::sleep(Duration::from_millis(250));
            }
            // Identical body on refresh: must NOT emit an update event.
            ok_json(json!({ "providers": [{ "slug": "nous" }] }))
        }
        _ => ok_json(json!({})),
    }));

    let up = GatewayPortalUpstream::offline();
    connect(&up, &url, "t1", "default");
    let (upd_tx, upd_rx) = mpsc::channel();
    up.settings_cache.set_on_update(Arc::new(move |u| {
        let _ = upd_tx.send(u);
    }));

    // Visit 1
    up.settings_cache.begin_visit();
    let s1 = up
        .api_request("GET", "/api/config/schema", None, &[], &[])
        .unwrap();
    let m1 = up
        .api_request(
            "GET",
            "/api/model/options",
            Some("explicit_only=1"),
            &[],
            &[],
        )
        .unwrap();
    assert_eq!(s1.body, br#"{"v":1}"#);
    assert_eq!(m1.body, br#"{"providers":[{"slug":"nous"}]}"#);

    // Visit 2 (simulates dropped & reopened webview)
    up.settings_cache.begin_visit();
    let t0 = Instant::now();
    let s2 = up
        .api_request("GET", "/api/config/schema", None, &[], &[])
        .unwrap();
    let m2 = up
        .api_request(
            "GET",
            "/api/model/options",
            Some("explicit_only=1"),
            &[],
            &[],
        )
        .unwrap();
    assert!(
        t0.elapsed() < Duration::from_millis(120),
        "must return cached at once"
    );
    assert_eq!(s2.body, br#"{"v":1}"#);
    assert_eq!(m2.body, br#"{"providers":[{"slug":"nous"}]}"#);

    // Release schema v2 refresh; update callback fires for schema only.
    let _ = gate_tx.send(());
    let upd = upd_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("changed schema must notify");
    assert_eq!(upd.path, "/api/config/schema");

    // Re-read inside visit 2 (simulating invalidateQueries) returns v2 with 0 extra gateway hits.
    let s2_fresh = up
        .api_request("GET", "/api/config/schema", None, &[], &[])
        .unwrap();
    assert_eq!(s2_fresh.body, br#"{"v":2}"#);
    assert_eq!(schema_hits.load(Ordering::SeqCst), 2);
    assert!(
        upd_rx.recv_timeout(Duration::from_millis(350)).is_err(),
        "unchanged model/options refresh must not emit update"
    );
    assert_eq!(model_hits.load(Ordering::SeqCst), 2);
}

#[test]
fn drops_cache_on_gateway_change_signout_and_agent_change() {
    crate::install_test_guards();
    let tag = Arc::new(Mutex::new("one-alpha".to_owned()));
    let tag_s = Arc::clone(&tag);
    let url1 = start_server(Arc::new(move |req| {
        ok_json(json!({ "tag": *tag_s.lock().unwrap(), "prof": req.profile }))
    }));
    let url2 = start_server(Arc::new(|req| {
        ok_json(json!({ "tag": "two", "prof": req.profile }))
    }));

    let up = GatewayPortalUpstream::offline();
    connect(&up, &url1, "t1", "alpha");
    up.settings_cache.begin_visit();
    let r = up
        .api_request("GET", "/api/config/schema", None, &[], &[])
        .unwrap();
    assert!(String::from_utf8_lossy(&r.body).contains("one-alpha"));
    let _ = up
        .api_request("GET", "/api/config", None, &[], &[])
        .unwrap();

    // Explicit "Applies to" beta profile inside alpha connection must NOT receive alpha's entry.
    *tag.lock().unwrap() = "one-beta".to_owned();
    let hdr_beta = vec![("x-hermes-profile".to_owned(), "beta".to_owned())];
    let rb = up
        .api_request("GET", "/api/config/schema", None, &hdr_beta, &[])
        .unwrap();
    assert!(String::from_utf8_lossy(&rb.body).contains("one-beta"));
    assert!(
        up.settings_cache
            .get_preview(None, Some("gamma"), "/api/config", None)
            .is_none()
    );

    // Agent change clears cache & previews.
    *tag.lock().unwrap() = "after-switch".to_owned();
    connect(&up, &url1, "t1", "beta");
    assert_eq!(up.settings_cache.memory_bytes().2, 0);
    assert!(
        up.settings_cache
            .get_preview(None, Some("alpha"), "/api/config", None)
            .is_none()
    );
    let r_after = up
        .api_request("GET", "/api/config/schema", None, &[], &[])
        .unwrap();
    assert!(String::from_utf8_lossy(&r_after.body).contains("after-switch"));

    // Gateway change clears cache.
    connect(&up, &url2, "t2", "beta");
    let r2 = up
        .api_request("GET", "/api/config/schema", None, &[], &[])
        .unwrap();
    assert!(String::from_utf8_lossy(&r2.body).contains("two"));

    // Sign-out clears cache.
    up.set_connection(None);
    assert_eq!(up.settings_cache.memory_bytes().2, 0);
}

#[test]
fn never_returns_stale_config_or_routing_from_api_request_and_drops_on_write() {
    crate::install_test_guards();
    let cfg_v = Arc::new(AtomicUsize::new(1));
    let rt_v = Arc::new(AtomicUsize::new(1));
    let schema_hits = Arc::new(AtomicUsize::new(0));
    let (cv, rv, sh) = (
        Arc::clone(&cfg_v),
        Arc::clone(&rt_v),
        Arc::clone(&schema_hits),
    );
    let url = start_server(Arc::new(move |req| {
        match (req.method.as_str(), req.target.as_str()) {
            ("GET", "/api/config") => ok_json(json!({ "v": cv.fetch_add(1, Ordering::SeqCst) })),
            ("GET", "/api/delegation/routing") => {
                ok_json(json!({ "v": rv.fetch_add(1, Ordering::SeqCst) }))
            }
            ("GET", "/api/config/schema") => {
                ok_json(json!({ "n": sh.fetch_add(1, Ordering::SeqCst) + 1 }))
            }
            ("POST" | "PUT", _) => ok_json(json!({ "ok": true })),
            _ => (404, String::new(), b"{}".to_vec()),
        }
    }));

    let up = GatewayPortalUpstream::offline();
    connect(&up, &url, "t1", "default");
    up.settings_cache.begin_visit();

    assert_eq!(
        up.api_request("GET", "/api/config", None, &[], &[])
            .unwrap()
            .body,
        br#"{"v":1}"#
    );
    assert_eq!(
        up.api_request("GET", "/api/delegation/routing", None, &[], &[])
            .unwrap()
            .body,
        br#"{"v":1}"#
    );
    assert_eq!(
        up.api_request("GET", "/api/config/schema", None, &[], &[])
            .unwrap()
            .body,
        br#"{"n":1}"#
    );

    // Previews exist for read-only display, but api_request NEVER serves stale config/routing.
    let prev = up
        .handle_settings_cache_bridge("settings.preview", &[json!({ "path": "/api/config" })])
        .unwrap();
    assert_eq!(prev, json!({ "ok": true, "data": { "v": 1 } }));
    assert_eq!(
        up.api_request("GET", "/api/config", None, &[], &[])
            .unwrap()
            .body,
        br#"{"v":2}"#
    );
    assert_eq!(
        up.api_request("GET", "/api/delegation/routing", None, &[], &[])
            .unwrap()
            .body,
        br#"{"v":2}"#
    );

    // Read-only / session-housekeeping POSTs do NOT drop cached schema or previews.
    let _ = up
        .api_request("POST", "/api/auth/ws-ticket", None, &[], &[])
        .unwrap();
    let _ = up
        .api_request("POST", "/api/webapp/experiments/evaluate", None, &[], b"{}")
        .unwrap();
    let _ = up
        .api_request("POST", "/api/sessions/owner-backfill", None, &[], b"{}")
        .unwrap();
    assert_eq!(
        up.api_request("GET", "/api/config/schema", None, &[], &[])
            .unwrap()
            .body,
        br#"{"n":1}"#
    );

    // Mutating write drops both SWR schema and previews.
    let _ = up
        .api_request("PUT", "/api/config", None, &[], b"{}")
        .unwrap();
    assert_eq!(
        up.handle_settings_cache_bridge("settings.preview", &[json!({ "path": "/api/config" })])
            .unwrap(),
        json!({ "ok": false })
    );
    assert_eq!(
        up.api_request("GET", "/api/config/schema", None, &[], &[])
            .unwrap()
            .body,
        br#"{"n":2}"#
    );
}

#[test]
fn failure_not_cached_retry_recovers_and_refresh_failure_keeps_cached() {
    crate::install_test_guards();
    let hits = Arc::new(AtomicUsize::new(0));
    let hs = Arc::clone(&hits);
    let url = start_server(Arc::new(move |_| {
        match hs.fetch_add(1, Ordering::SeqCst) + 1 {
            1 => (503, String::new(), br#"{"detail":"down"}"#.to_vec()),
            2 => ok_json(json!({ "providers": [{ "slug": "v1" }] })),
            3 => (503, String::new(), br#"{"detail":"down again"}"#.to_vec()),
            _ => ok_json(json!({ "providers": [{ "slug": "v2" }] })),
        }
    }));

    let up = GatewayPortalUpstream::offline();
    connect(&up, &url, "t1", "default");
    up.settings_cache.begin_visit();

    assert_eq!(
        up.api_request(
            "GET",
            "/api/model/options",
            Some("explicit_only=1"),
            &[],
            &[]
        )
        .unwrap()
        .status,
        503
    );
    assert_eq!(up.settings_cache.memory_bytes().2, 0);

    // Retry recovers and caches v1.
    let ok1 = up
        .api_request(
            "GET",
            "/api/model/options",
            Some("explicit_only=1"),
            &[],
            &[],
        )
        .unwrap();
    assert_eq!(ok1.status, 200);
    assert!(String::from_utf8_lossy(&ok1.body).contains("v1"));

    // Visit 2 background refresh fails (503), so v1 stays kept.
    up.settings_cache.begin_visit();
    let cached = up
        .api_request(
            "GET",
            "/api/model/options",
            Some("explicit_only=1"),
            &[],
            &[],
        )
        .unwrap();
    assert!(String::from_utf8_lossy(&cached.body).contains("v1"));
    thread::sleep(Duration::from_millis(120));
    assert_eq!(hits.load(Ordering::SeqCst), 3);

    // Explicit refresh=1 bypasses cache and updates the non-refresh entry to v2.
    let fresh = up
        .api_request(
            "GET",
            "/api/model/options",
            Some("explicit_only=1&refresh=1"),
            &[],
            &[],
        )
        .unwrap();
    assert!(String::from_utf8_lossy(&fresh.body).contains("v2"));
    let after = up
        .api_request(
            "GET",
            "/api/model/options",
            Some("explicit_only=1"),
            &[],
            &[],
        )
        .unwrap();
    assert!(String::from_utf8_lossy(&after.body).contains("v2"));
    assert_eq!(hits.load(Ordering::SeqCst), 4);
}

#[test]
fn concurrent_duplicate_config_reads_coalesce_across_equivalent_scopes() {
    crate::install_test_guards();
    let hits = Arc::new(AtomicUsize::new(0));
    let hs = Arc::clone(&hits);
    let url = start_server(Arc::new(move |_| {
        hs.fetch_add(1, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(120));
        ok_json(json!({ "ok": true }))
    }));

    let up = GatewayPortalUpstream::offline();
    up.set_own_connection_id("local");
    connect(&up, &url, "t1", "default");
    let barrier = Arc::new(Barrier::new(5));
    let variants: Vec<Vec<(String, String)>> = vec![
        vec![],
        vec![("x-hermes-profile".into(), "default".into())],
        vec![("x-hermes-connection-id".into(), "local".into())],
        vec![
            ("x-hermes-profile".into(), "default".into()),
            ("x-hermes-connection-id".into(), "local".into()),
        ],
        vec![],
    ];
    let handles: Vec<_> = variants
        .into_iter()
        .map(|hdrs| {
            let (u, b) = (up.clone(), Arc::clone(&barrier));
            thread::spawn(move || {
                b.wait();
                u.api_request("GET", "/api/config", None, &hdrs, &[])
                    .unwrap()
                    .status
            })
        })
        .collect();
    for h in handles {
        assert_eq!(h.join().unwrap(), 200);
    }
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[test]
fn memory_cap_evicts_lru_and_rejects_oversized_or_no_store() {
    crate::install_test_guards();
    let big = vec![b'a'; MAX_ENTRY_BYTES + 16];
    let chunk = format!(r#"{{"d":"{}"}}"#, "x".repeat(900 * 1024));
    let (big_s, chunk_s) = (Arc::new(big), Arc::new(chunk));
    let url = start_server(Arc::new(move |req| {
        if req.target.contains("big=1") {
            return (200, String::new(), (*big_s).clone());
        }
        if req.target.contains("nostore=1") {
            return (200, "Cache-Control: no-store\r\n".into(), b"{}".to_vec());
        }
        (200, String::new(), chunk_s.as_bytes().to_vec())
    }));

    let up = GatewayPortalUpstream::offline();
    connect(&up, &url, "t1", "default");
    let _ = up
        .api_request("GET", "/api/config/schema", Some("big=1"), &[], &[])
        .unwrap();
    let _ = up
        .api_request("GET", "/api/config/schema", Some("nostore=1"), &[], &[])
        .unwrap();
    assert_eq!(up.settings_cache.memory_bytes(), (0, 0, 0));

    // Insert 6 distinct ~900 KiB entries (~5.4 MiB); cap must hold total <= MAX_TOTAL_BYTES (4 MiB).
    for i in 0..6 {
        let q = format!("k={i}");
        let _ = up
            .api_request("GET", "/api/config/schema", Some(&q), &[], &[])
            .unwrap();
    }
    let (swr_b, prev_b, count) = up.settings_cache.memory_bytes();
    assert!(
        swr_b + prev_b <= MAX_TOTAL_BYTES,
        "bytes={}",
        swr_b + prev_b
    );
    assert!(count >= 1 && count <= 4, "count={count}");
}

#[test]
fn native_model_options_seed_serves_refreshes_and_guards_digest_and_rev() {
    crate::install_test_guards();
    let hits = Arc::new(AtomicUsize::new(0));
    let hs = Arc::clone(&hits);
    let url = start_server(Arc::new(move |_| {
        hs.fetch_add(1, Ordering::SeqCst);
        ok_json(json!({ "providers": [{ "slug": "fresh" }] }))
    }));

    let up = GatewayPortalUpstream::offline();
    let c = conn(&url, "t1", "default");
    let digest = connection_identity_digest(&c);
    up.set_connection(Some(c));

    let seeded = br#"{"providers":[{"slug":"seeded"}]}"#;
    assert!(
        !up.settings_cache
            .seed_model_options([0u8; 32], "default", 5, seeded)
    );
    assert!(
        up.settings_cache
            .seed_model_options(digest, "default", 5, seeded)
    );

    // First settings visit serves seeded snapshot immediately and refreshes in background.
    up.settings_cache.begin_visit();
    let first = up
        .api_request(
            "GET",
            "/api/model/options",
            Some("explicit_only=1"),
            &[],
            &[],
        )
        .unwrap();
    assert!(String::from_utf8_lossy(&first.body).contains("seeded"));
    thread::sleep(Duration::from_millis(120));
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // After a write, re-seeding the same rev 5 is refused; rev 6 is accepted.
    let _ = up
        .api_request("POST", "/api/env", None, &[], b"{}")
        .unwrap();
    assert!(
        !up.settings_cache
            .seed_model_options(digest, "default", 5, seeded)
    );
    assert!(
        up.settings_cache
            .seed_model_options(digest, "default", 6, seeded)
    );
}

#[test]
fn prefetch_ignores_non_settings_routes_and_scopes_agent_profile() {
    crate::install_test_guards();
    let seen: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let seen_s = Arc::clone(&seen);
    let url = start_server(Arc::new(move |req| {
        seen_s.lock().unwrap().push((req.target, req.profile));
        ok_json(json!({}))
    }));

    let up = GatewayPortalUpstream::offline();
    connect(&up, &url, "t1", "default");
    for r in [
        "/settings",
        "/inbox",
        "/__wings_blank",
        "/settings?tab=about",
    ] {
        up.prefetch_settings_route(r, "default", "local");
    }
    thread::sleep(Duration::from_millis(80));
    assert!(
        seen.lock().unwrap().is_empty(),
        "unexpected prefetch: {:?}",
        *seen.lock().unwrap()
    );

    up.prefetch_settings_route(
        "/settings?agentProfile=research&panel=settings",
        "default",
        "local",
    );
    thread::sleep(Duration::from_millis(150));
    let got = seen.lock().unwrap().clone();
    assert!(
        got.iter()
            .any(|(t, p)| t == "/api/config/schema?profile=research" && p == "research"),
        "got={got:?}"
    );
    assert!(
        got.iter()
            .any(|(t, p)| t == "/api/config?profile=research" && p == "research"),
        "got={got:?}"
    );
}

#[path = "upstream_settings_cache_race_tests.rs"]
mod race_tests;
