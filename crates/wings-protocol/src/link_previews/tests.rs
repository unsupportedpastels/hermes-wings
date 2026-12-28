use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const PR_252_JSON: &str = r#"{"owner":"acme","repo":"widget-app","number":252,"state":"merged","title":"Fix layout sync","bodyExcerpt":"Aligns cache","headRef":"fix/sample","baseRef":"main","author":"dev-one","updatedAt":"2026-12-17T21:00:00Z","additions":733,"deletions":13,"changedFiles":14,"isPrivate":true,"url":"https://github.com/acme/widget-app/pull/252"}"#;
const ISS_418_JSON: &str = r#"{"workspace":"acme","identifier":"ENG-418","title":"Stabilize sidebar filter counts","bodyExcerpt":"Drop archived","stateName":"In Progress","stateType":"started","priority":2,"priorityLabel":"High","assignee":"dev-one","teamName":"Engineering","updatedAt":"2026-12-17T22:30:00Z","url":"https://linear.app/acme/issue/ENG-418/stabilize-sidebar-filter-counts"}"#;

fn mk_conn(url: String, token: &str) -> Connection {
    Connection {
        url,
        token: token.into(),
        oauth: false,
        profile: "primary-agent".into(),
    }
}

#[test]
fn parse_and_detect_links_ignoring_code() {
    let pr = parse_github_pr_url("https://github.com/acme/widget-app/pull/252/files?w=1#diff-1")
        .expect("valid PR URL");
    assert_eq!(pr.key(), "acme/widget-app#252");
    assert_eq!(pr.subpath, "files");
    assert_eq!(pr.fragment, "diff-1");
    for bad in [
        "https://github.com/acme/widget-app/pull/0252",
        "https://github.com:444/acme/widget-app/pull/252",
        "https://evil.example.test/acme/widget-app/pull/252",
        "https://github.com/acme/../pull/252",
        "ftp://github.com/acme/widget-app/pull/252",
    ] {
        assert!(parse_github_pr_url(bad).is_none(), "expected reject: {bad}");
    }

    let iss = parse_linear_issue_url("https://linear.app/Acme/issue/eng-418/fix#c1")
        .expect("valid Linear URL");
    assert_eq!(iss.workspace, "acme");
    assert_eq!(iss.identifier, "ENG-418");
    assert_eq!(iss.slug, "fix");
    assert_eq!(iss.fragment, "c1");
    assert!(parse_linear_issue_url("https://linear.app/acme/issue/ENG-0418").is_none());
    assert!(parse_linear_issue_url("https://linear.app/acme/issue/ENG-418/a/b").is_none());

    assert!(is_restated_pr_label("PR #252", &pr));
    assert!(!is_restated_pr_label("acme/widget-app#252", &pr));
    assert!(is_restated_linear_label("eng-418", &iss));

    let md = "See [PR](https://github.com/acme/widget-app/pull/252) and \
        https://linear.app/acme/issue/ENG-418/fix.\n\
        Inline `https://github.com/acme/widget-app/pull/999` is skipped.\n\
        ```rust\n// https://github.com/acme/widget-app/pull/888\n\
        // https://linear.app/acme/issue/ENG-888\n```\n\
        Dup https://github.com/acme/widget-app/pull/252.\n";
    let detected = detect_links_in_text(md);
    assert_eq!(detected.len(), 2);
    assert!(matches!(&detected[0], DetectedLink::GitHubPr(p) if p.key() == "acme/widget-app#252"));
    assert!(matches!(&detected[1], DetectedLink::LinearIssue(i) if i.key() == "acme/ENG-418"));
}

#[test]
fn cache_enforces_ttl_and_fifo_eviction() {
    let (t0, sec) = (Instant::now(), Duration::from_secs);
    let mut cache = LinkPreviewCache::new(2);
    cache.insert_at("a".into(), 1, sec(10), t0);
    cache.insert_at("b".into(), 2, sec(10), t0 + sec(1));
    assert_eq!(cache.get_at("a", t0 + sec(2)), Some(&1));
    cache.insert_at("c".into(), 3, sec(10), t0 + sec(2));
    assert_eq!(cache.len(), 2);
    assert_eq!(cache.get_at("a", t0 + sec(3)), None);
    assert_eq!(cache.get_at("b", t0 + sec(12)), None);
    assert_eq!(cache.get_at("c", t0 + sec(11)), Some(&3));
}

#[test]
fn rejects_non_loopback_http_and_embedded_credentials() {
    let with_creds = format!("https://{}:{}@remote.example.test", "demo", "placeholder");
    for bad in [
        "http://remote.example.test:8642",
        with_creds.as_str(),
        "https://remote.example.test?query=1",
        "file:///etc/hosts",
    ] {
        assert!(matches!(
            validate_gateway_base(&mk_conn(bad.into(), "")),
            Err(LinkPreviewError::InvalidUrl(_))
        ));
    }
}

#[tokio::test]
async fn client_mock_server_auth_cache_redirects_and_concurrency() {
    let hits = Arc::new(AtomicUsize::new(0));
    let in_flight = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let (hits_bg, cur_bg, peak_bg) = (Arc::clone(&hits), Arc::clone(&in_flight), Arc::clone(&peak));

    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            let (hits, cur, peak) = (
                Arc::clone(&hits_bg),
                Arc::clone(&cur_bg),
                Arc::clone(&peak_bg),
            );
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let tgt = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("");
                assert!(!tgt.contains("synthetic-tok"));
                let ok = req
                    .lines()
                    .any(|l| l.eq_ignore_ascii_case("x-hermes-session-token: synthetic-tok"));
                let (st, hdr, body) = if !ok {
                    (
                        "401 Unauthorized",
                        "",
                        r#"{"detail":"Unauthorized"}"#.to_owned(),
                    )
                } else if tgt.contains("github-pr?") && tgt.contains("number=252") {
                    hits.fetch_add(1, Ordering::SeqCst);
                    ("200 OK", "", PR_252_JSON.to_owned())
                } else if tgt.contains("github-pr?") && tgt.contains("number=302") {
                    (
                        "302 Found",
                        "Location: https://evil.example.test/\r\n",
                        String::new(),
                    )
                } else if tgt.contains("github-pr?") && tgt.contains("number=50") {
                    let active = cur.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(active, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(40)).await;
                    cur.fetch_sub(1, Ordering::SeqCst);
                    ("404 Not Found", "", r#"{"detail":"Not found"}"#.to_owned())
                } else if tgt.contains("linear/issue?") && tgt.contains("ENG-418") {
                    hits.fetch_add(1, Ordering::SeqCst);
                    ("200 OK", "", ISS_418_JSON.to_owned())
                } else {
                    ("404 Not Found", "", r#"{}"#.to_owned())
                };
                let resp = format!(
                    "HTTP/1.1 {st}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{hdr}Connection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes()).await;
            });
        }
    });

    let client = Arc::new(LinkPreviewClient::new().expect("client"));
    assert_eq!(client.max_concurrent(), MAX_CONCURRENT);
    let conn = mk_conn(format!("http://{addr}"), "synthetic-tok");

    let pr_ref = parse_github_pr_url("https://github.com/acme/widget-app/pull/252").expect("pr");
    let pr = client.fetch_github_pr(&conn, &pr_ref).await.expect("ok");
    assert_eq!(pr.state, GitHubPrState::Merged);
    assert!(pr.is_private);
    assert_eq!(pr.additions, Some(733));
    assert_eq!(pr.deletions, Some(13));
    let _ = client
        .fetch_github_pr(&conn, &pr_ref)
        .await
        .expect("cached");
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    let ir = parse_linear_issue_url("https://linear.app/acme/issue/ENG-418/fix").expect("issue");
    let iss = client.fetch_linear_issue(&conn, &ir).await.expect("ok");
    assert_eq!(iss.identifier, "ENG-418");
    assert_eq!(iss.state_type, LinearIssueStateType::Started);
    assert_eq!(iss.description_excerpt, "Drop archived");
    assert_eq!(hits.load(Ordering::SeqCst), 2);

    let r302 = parse_github_pr_url("https://github.com/acme/widget-app/pull/302").expect("302");
    assert_eq!(
        client.fetch_github_pr(&conn, &r302).await,
        Err(LinkPreviewError::RedirectBlocked(302))
    );

    let mut tasks = Vec::new();
    for i in 0..8u32 {
        let c = Arc::clone(&client);
        let cn = conn.clone();
        let r = parse_github_pr_url(&format!("https://github.com/acme/widget-app/pull/50{i}"))
            .expect("ref");
        tasks.push(tokio::spawn(
            async move { c.fetch_github_pr(&cn, &r).await },
        ));
    }
    for task in tasks {
        assert_eq!(task.await.expect("join"), Err(LinkPreviewError::NotFound));
    }
    assert!(peak.load(Ordering::SeqCst) <= MAX_CONCURRENT);

    client.clear_cache();
    let err = client
        .fetch_github_pr(&mk_conn(conn.url, "wrong-tok"), &pr_ref)
        .await
        .expect_err("401");
    assert_eq!(err, LinkPreviewError::Unauthorized);
    assert!(!err.to_string().contains("wrong-tok"));
}

#[test]
fn sanitize_strips_url_queries_ctrl_oversized_and_blocks_reserved_headers() {
    let mut pr: GitHubPrPreview = serde_json::from_str(PR_252_JSON).expect("pr");
    pr.url = "https://github.com/acme/widget-app/pull/252?token=sec1#access_token=sec2".into();
    assert_eq!(
        sanitize::sanitize_pr(pr.clone()).url,
        "https://github.com/acme/widget-app/pull/252"
    );

    pr.url = "https://github.com/ac\r\nme/widget-app/pull/252".into();
    assert!(sanitize::sanitize_pr(pr.clone()).url.is_empty());

    pr.url = format!(
        "https://github.com/acme/widget-app/pull/252/{}",
        "a".repeat(2100)
    );
    assert!(sanitize::sanitize_pr(pr).url.is_empty());

    let mut iss: LinearIssuePreview = serde_json::from_str(ISS_418_JSON).expect("iss");
    iss.url = " https://linear.app/acme/issue/ENG-418/fix?jwt=sec3#frag ".into();
    assert_eq!(
        sanitize::sanitize_issue(iss.clone()).url,
        "https://linear.app/acme/issue/ENG-418/fix"
    );

    iss.url = "https://linear.app/ac\tme/issue/ENG-418".into();
    assert!(sanitize::sanitize_issue(iss.clone()).url.is_empty());

    iss.url = format!("https://linear.app/acme/issue/ENG-418/{}", "s".repeat(2100));
    assert!(sanitize::sanitize_issue(iss).url.is_empty());

    for hdr in [
        "Host",
        "Origin",
        "Content-Length",
        "Transfer-Encoding",
        "Connection",
        "Upgrade",
        "Proxy-Connection",
        "Proxy-Authorization",
        "Authorization",
        "X-Hermes-Session-Token",
        "X-Hermes-Profile",
        "X-Hermes-Connection-Id",
        "X-Hermes-Gateway-Ticket",
        "Sec-Fetch-Site",
    ] {
        assert!(sanitize::is_blocked_runtime_header(hdr, None), "{hdr}");
    }
    assert!(sanitize::is_blocked_runtime_header(
        "X-Custom-Auth",
        Some("x-custom-auth")
    ));
    assert!(!sanitize::is_blocked_runtime_header(
        "CF-Access-Client-Id",
        Some("authorization")
    ));
}

#[test]
fn cache_overflow_ttl_does_not_evict_live_entries() {
    let t0 = Instant::now();
    let mut cache = LinkPreviewCache::new(1);
    cache.insert_at("keep".into(), 42, Duration::from_secs(60), t0);
    cache.insert_at("overflow".into(), 99, Duration::MAX, t0);
    assert_eq!(cache.len(), 1);
    assert_eq!(cache.get_at("keep", t0), Some(&42));
}

#[test]
fn strip_inline_code_and_trim_punct_handle_edges_and_scale_linearly() {
    let run_strip = |s: &str| {
        let mut out = String::new();
        sanitize::strip_inline_code(s, &mut out);
        out
    };
    assert_eq!(run_strip(""), "");
    assert_eq!(run_strip("héllo `cödé` wörld"), "héllo   wörld");
    assert_eq!(run_strip("`` `inner` `` ok"), "  ok");
    assert_eq!(run_strip("`unclosed ``pair`` tail"), "`unclosed   tail");
    assert_eq!(run_strip("`outer ``inner`` end`"), " ");

    for (raw, want) in [
        ("", ""),
        (
            "https://github.com/a/b/pull/1.",
            "https://github.com/a/b/pull/1",
        ),
        (
            "https://github.com/a/b/pull/1(foo)",
            "https://github.com/a/b/pull/1(foo)",
        ),
        (
            "https://github.com/a/b/pull/1(foo))",
            "https://github.com/a/b/pull/1(foo)",
        ),
        (
            "https://github.com/a/b/pull/1(foo)))].",
            "https://github.com/a/b/pull/1(foo)",
        ),
        (
            "https://github.com/a/b/pull/1/café).",
            "https://github.com/a/b/pull/1/café",
        ),
        ("[()]))", "[()]"),
        (")))", ""),
    ] {
        assert_eq!(sanitize::trim_trailing_url_punct(raw), want, "{raw:?}");
    }

    // Distinct-length unmatched backtick runs (~180 KiB) previously rescanned to EOL per run.
    let mut adversarial_bt = String::with_capacity(200_000);
    for len in 1..=600 {
        adversarial_bt.extend(std::iter::repeat_n('`', len));
        adversarial_bt.push('x');
    }
    let start_bt = Instant::now();
    let stripped = run_strip(&adversarial_bt);
    assert_eq!(stripped, adversarial_bt);
    assert!(
        start_bt.elapsed() < Duration::from_secs(2),
        "strip_inline_code took {:?}",
        start_bt.elapsed()
    );

    // 100k unmatched trailing closing parens/brackets previously triggered O(N^2) count_byte scans.
    let base = "https://github.com/acme/widget-app/pull/252";
    let mut adversarial_url = format!("{base}/x");
    adversarial_url.extend(std::iter::repeat_n(')', 50_000));
    adversarial_url.extend(std::iter::repeat_n(']', 50_000));
    let start_trim = Instant::now();
    assert_eq!(
        sanitize::trim_trailing_url_punct(&adversarial_url),
        format!("{base}/x")
    );
    assert!(
        start_trim.elapsed() < Duration::from_secs(2),
        "trim_trailing_url_punct took {:?}",
        start_trim.elapsed()
    );
}

#[tokio::test]
async fn client_rejects_bad_urls_and_non_graphic_tokens_without_dialing() {
    let silent = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let base = format!("http://{}", silent.local_addr().expect("addr"));
    let client = LinkPreviewClient::new().expect("client");
    let pr = parse_github_pr_url("https://github.com/acme/widget-app/pull/252").expect("pr");
    for bad_url in [
        "http://127.0.0.1:8642\\evil",
        "https://gw.example.test\r\n/api",
        "https://gw.example.test/a\x01b",
    ] {
        assert!(matches!(
            client
                .fetch_github_pr(&mk_conn(bad_url.into(), ""), &pr)
                .await,
            Err(LinkPreviewError::InvalidUrl(_))
        ));
    }
    for oauth in [false, true] {
        for bad_tok in [
            " ",
            "tok bad",
            "tok\tbad",
            "tok\r\n",
            "tok\x7f",
            "tok\u{00e9}",
        ] {
            let conn = Connection {
                url: base.clone(),
                token: bad_tok.into(),
                oauth,
                profile: "default".into(),
            };
            assert!(
                matches!(
                    client.fetch_github_pr(&conn, &pr).await,
                    Err(LinkPreviewError::InvalidUrl(_))
                ),
                "oauth={oauth} tok={bad_tok:?}"
            );
        }
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(20), silent.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn client_oauth_401_retries_once_and_stops_on_unchanged_or_repeat() {
    use crate::credentials::{
        NativeTokenSet, StoredRecord, clear_runtime_record, sync_runtime_record,
    };
    async fn run_seq(
        responses: &[(&'static str, &'static str)],
        token: &str,
        oauth: bool,
    ) -> (Result<GitHubPrPreview, LinkPreviewError>, Vec<String>) {
        let responses = responses.to_vec();
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("addr"));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_bg = Arc::clone(&seen);
        let srv = tokio::spawn(async move {
            for (st, body) in responses {
                let Ok((mut s, _)) = listener.accept().await else {
                    break;
                };
                let mut req = Vec::new();
                let mut buf = [0u8; 4096];
                while !req.windows(4).any(|w| w == b"\r\n\r\n") && req.len() < 8192 {
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    req.extend_from_slice(&buf[..n]);
                }
                seen_bg
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&req).into_owned());
                let resp = format!(
                    "HTTP/1.1 {st}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes()).await;
                let _ = s.shutdown().await;
            }
        });
        sync_runtime_record(
            &base,
            &StoredRecord {
                oauth: Some(NativeTokenSet {
                    access_token: token.into(),
                    refresh_token: "rt-lp".into(),
                    expires_at: 2_500_000_000,
                    provider: "nous".into(),
                    user_id: "u1".into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        );
        let conn = Connection {
            url: base.clone(),
            token: token.into(),
            oauth,
            profile: "default".into(),
        };
        let pr = parse_github_pr_url("https://github.com/acme/widget-app/pull/252").expect("pr");
        let res = LinkPreviewClient::new()
            .expect("client")
            .fetch_github_pr(&conn, &pr)
            .await;
        clear_runtime_record(&base);
        srv.await.expect("server");
        let out = seen.lock().unwrap().clone();
        (res, out)
    }

    let u401 = "401 Unauthorized";
    let ok = "200 OK";
    let rot = r#"{"access_token":"new-lp-tok","refresh_token":"rt2","expires_at":2500000000}"#;
    let same = r#"{"access_token":"same-lp","refresh_token":"rt1","expires_at":2500000000}"#;
    let (res, seen) = run_seq(
        &[(u401, "{}"), (ok, rot), (ok, PR_252_JSON)],
        "old-lp",
        true,
    )
    .await;
    assert_eq!(res.expect("retried").number, 252);
    assert_eq!(seen.len(), 3);
    assert!(seen[1].starts_with("POST /auth/native/refresh "));
    let h2 = seen[2].to_ascii_lowercase();
    assert!(h2.contains(&format!("{}: {} new-lp-tok\r\n", "authorization", "bearer")));

    let (r_same, s_same) = run_seq(&[(u401, "{}"), (ok, same)], "same-lp", true).await;
    assert_eq!(
        (r_same, s_same.len()),
        (Err(LinkPreviewError::Unauthorized), 2)
    );

    let (r_rep, s_rep) = run_seq(&[(u401, "{}"), (ok, rot), (u401, "{}")], "old-lp", true).await;
    assert_eq!(
        (r_rep, s_rep.len()),
        (Err(LinkPreviewError::Unauthorized), 3)
    );

    let (r_sess, s_sess) = run_seq(&[(u401, "{}")], "sess-lp", false).await;
    assert_eq!(
        (r_sess, s_sess.len()),
        (Err(LinkPreviewError::Unauthorized), 1)
    );
}

#[tokio::test]
async fn unsupported_route_classification_token_isolation_and_fresh_fetch() {
    let hits = Arc::new(AtomicUsize::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let hits_bg = Arc::clone(&hits);
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            let hits = Arc::clone(&hits_bg);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                hits.fetch_add(1, Ordering::SeqCst);
                let (code, ct, body) = if req.contains("number=405") {
                    (
                        "405 Method Not Allowed",
                        "application/json",
                        r#"{"detail":"Method Not Allowed"}"#,
                    )
                } else if req.contains("number=501") {
                    ("501 Not Implemented", "text/plain", "Not Implemented")
                } else if req.contains("number=4041") {
                    (
                        "404 Not Found",
                        "application/json",
                        r#"{"detail":"Not Found"}"#,
                    )
                } else if req.contains("number=4042") {
                    (
                        "404 Not Found",
                        "application/json",
                        r#"{"detail":"Pull request not found"}"#,
                    )
                } else if req.contains("number=4043") {
                    (
                        "404 Not Found",
                        "text/html",
                        "<!doctype html><h1>Not Found</h1>",
                    )
                } else if req
                    .to_ascii_lowercase()
                    .contains("x-hermes-session-token: tok-b")
                {
                    (
                        "404 Not Found",
                        "application/json",
                        r#"{"detail":"Not Found"}"#,
                    )
                } else {
                    ("200 OK", "application/json", PR_252_JSON)
                };
                let resp = format!(
                    "HTTP/1.1 {code}\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes()).await;
            });
        }
    });
    let base = format!("http://{addr}");
    let pr = |n: u32| GitHubPrRef {
        owner: "acme".into(),
        repo: "widget-app".into(),
        number: n,
        subpath: String::new(),
        fragment: String::new(),
    };
    let conn_a = mk_conn(base.clone(), "tok-a");
    let conn_b = mk_conn(base, "tok-b");
    let client = LinkPreviewClient::new().expect("client");
    assert!(matches!(
        client.fetch_github_pr(&conn_a, &pr(4041)).await,
        Err(LinkPreviewError::Unsupported)
    ));
    assert!(matches!(
        client.fetch_github_pr(&conn_a, &pr(4043)).await,
        Err(LinkPreviewError::Unsupported)
    ));
    assert!(matches!(
        client.fetch_github_pr(&conn_a, &pr(405)).await,
        Err(LinkPreviewError::Unsupported)
    ));
    assert!(matches!(
        client.fetch_github_pr(&conn_a, &pr(501)).await,
        Err(LinkPreviewError::Unsupported)
    ));
    assert!(matches!(
        client.fetch_github_pr(&conn_a, &pr(4042)).await,
        Err(LinkPreviewError::NotFound)
    ));
    assert!(matches!(
        client.fetch_github_pr(&conn_a, &pr(4041)).await,
        Err(LinkPreviewError::NotFound)
    ));
    let before = hits.load(Ordering::SeqCst);
    assert!(client.fetch_github_pr(&conn_a, &pr(252)).await.is_ok());
    assert!(client.fetch_github_pr(&conn_a, &pr(252)).await.is_ok());
    assert_eq!(hits.load(Ordering::SeqCst), before + 1);
    assert!(
        client
            .fetch_github_pr_fresh(&conn_a, &pr(252))
            .await
            .is_ok()
    );
    assert_eq!(hits.load(Ordering::SeqCst), before + 2);
    assert!(client.fetch_github_pr(&conn_b, &pr(252)).await.is_err());
    assert_eq!(hits.load(Ordering::SeqCst), before + 3);
}
