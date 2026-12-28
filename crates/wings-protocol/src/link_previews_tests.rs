use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn pr_ref(number: u32) -> GitHubPrRef {
    parse_github_pr_url(&format!("https://github.com/acme/widget-app/pull/{number}"))
        .expect("valid PR ref")
}

fn conn(addr: std::net::SocketAddr) -> Connection {
    Connection {
        url: format!("http://{addr}"),
        token: "tok-preview".into(),
        oauth: false,
        profile: "default".into(),
    }
}

fn valid_pr_json_of_len(target_len: usize) -> String {
    let prefix = r#"{"owner":"acme","repo":"widget-app","number":1,"state":"open","title":""#;
    let suffix = r#""}"#;
    let pad = target_len
        .checked_sub(prefix.len() + suffix.len())
        .expect("target_len must exceed JSON framing");
    format!("{prefix}{}{suffix}", "x".repeat(pad))
}

#[tokio::test]
async fn rejects_responses_exceeding_max_preview_response_bytes() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");

    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let first = String::from_utf8_lossy(&buf[..n])
                    .lines()
                    .next()
                    .unwrap_or("")
                    .to_owned();
                if first.contains("number=1") {
                    let body = valid_pr_json_of_len(MAX_PREVIEW_RESPONSE_BYTES);
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(body.as_bytes()).await;
                } else if first.contains("number=2") {
                    let hdr = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 1073741824\r\nConnection: close\r\n\r\n";
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.shutdown().await;
                } else if first.contains("number=3") {
                    let body = valid_pr_json_of_len(MAX_PREVIEW_RESPONSE_BYTES + 1);
                    let hdr = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n";
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    for chunk in body.as_bytes().chunks(8192) {
                        if sock.write_all(chunk).await.is_err() {
                            break;
                        }
                    }
                    let _ = sock.shutdown().await;
                }
            });
        }
    });

    let client = LinkPreviewClient::new().expect("client");
    let c = conn(addr);

    let ok = client
        .fetch_github_pr(&c, &pr_ref(1))
        .await
        .expect("exact limit accepted");
    assert_eq!(ok.number, 1);

    assert_eq!(
        client.fetch_github_pr(&c, &pr_ref(2)).await,
        Err(LinkPreviewError::InvalidResponse),
        "oversized Content-Length must be rejected before reading body"
    );

    assert_eq!(
        client.fetch_github_pr(&c, &pr_ref(3)).await,
        Err(LinkPreviewError::InvalidResponse),
        "oversized streamed body without Content-Length must be rejected"
    );
}

#[tokio::test]
async fn sanitizes_oversized_fields_unsafe_urls_invalid_refs_and_runtime_headers() {
    use crate::credentials::{
        StoredRecord, clear_runtime_record, deny_os_keychain, sync_runtime_record,
    };
    deny_os_keychain();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let base = format!("http://{addr}");
    sync_runtime_record(
        &base,
        &StoredRecord {
            headers: vec![
                ("Host".into(), "spoof.example.test".into()),
                ("Origin".into(), "https://spoof.example.test".into()),
                ("X-Hermes-Session-Token".into(), "spoof-tok".into()),
                ("X-Allowed".into(), "yes".into()),
            ],
            ..Default::default()
        },
    );
    let long_title = "é".repeat(400);
    let long_body = "b".repeat(500);
    let labels: Vec<serde_json::Value> = (0..12)
        .map(|i| serde_json::json!({"name": format!("lbl-{i}-{}", "z".repeat(80)), "color": "#123456"}))
        .collect();
    let pr_json = serde_json::json!({
        "owner": "acme", "repo": "widget-app", "number": 9, "state": "open",
        "title": long_title, "bodyExcerpt": long_body,
        "url": "javascript:alert(1)"
    })
    .to_string();
    let iss_json = serde_json::json!({
        "workspace": "acme", "identifier": "ENG-9", "stateType": "started",
        "title": long_title, "bodyExcerpt": long_body,
        "labels": labels, "url": "file:///etc/passwd"
    })
    .to_string();

    tokio::spawn(async move {
        for body in [pr_json, iss_json] {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let mut buf = [0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
            assert!(!req.contains("spoof.example.test"));
            assert!(!req.contains("spoof-tok"));
            assert!(req.contains("x-allowed: yes\r\n"));
            let hdr = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = sock.write_all(hdr.as_bytes()).await;
            let _ = sock.write_all(body.as_bytes()).await;
        }
    });

    let client = LinkPreviewClient::new().expect("client");
    let c = conn(addr);
    let pr = client.fetch_github_pr(&c, &pr_ref(9)).await.expect("pr");
    assert_eq!(pr.title.chars().count(), 257);
    assert!(pr.title.ends_with('…'));
    assert_eq!(pr.body_excerpt.chars().count(), 281);
    assert!(pr.url.is_empty());

    let iss_ref = parse_linear_issue_url("https://linear.app/acme/issue/ENG-9").unwrap();
    let iss = client
        .fetch_linear_issue(&c, &iss_ref)
        .await
        .expect("issue");
    assert_eq!(iss.title.chars().count(), 257);
    assert_eq!(iss.description_excerpt.chars().count(), 281);
    assert_eq!(iss.labels.len(), 8);
    assert_eq!(iss.labels[0].name.chars().count(), 65);
    assert!(iss.url.is_empty());
    clear_runtime_record(&base);

    let bad_pr = GitHubPrRef {
        owner: "../bad".into(),
        repo: "x".into(),
        number: 1,
        subpath: String::new(),
        fragment: String::new(),
    };
    assert_eq!(
        client.fetch_github_pr(&c, &bad_pr).await,
        Err(LinkPreviewError::BadRequest)
    );
    let bad_iss = LinearIssueRef {
        workspace: "acme".into(),
        identifier: "BAD-01".into(),
        slug: String::new(),
        fragment: String::new(),
    };
    assert_eq!(
        client.fetch_linear_issue(&c, &bad_iss).await,
        Err(LinkPreviewError::BadRequest)
    );
    assert!(is_restated_pr_label(
        "HTTPS://github.com/acme/widget-app/pull/9",
        &pr_ref(9)
    ));
    let mut cache: LinkPreviewCache<u8> = LinkPreviewCache::new(4);
    cache.insert("k".into(), 1, Duration::MAX);
    assert!(cache.is_empty());
}

#[tokio::test]
async fn maps_http_304_to_http_status_and_302_to_redirect_blocked() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");

    let server = tokio::spawn(async move {
        for _ in 0..2 {
            let (mut sock, _) = listener.accept().await.expect("accept");
            let mut req = Vec::new();
            let mut buf = [0u8; 1024];
            while !req.windows(4).any(|w| w == b"\r\n\r\n") && req.len() < 8192 {
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..n]);
            }
            let first = String::from_utf8_lossy(&req)
                .lines()
                .next()
                .unwrap_or("")
                .to_owned();
            let resp = if first.contains("number=304") {
                "HTTP/1.1 304 Not Modified\r\nConnection: close\r\n\r\n"
            } else if first.contains("number=302") {
                "HTTP/1.1 302 Found\r\nLocation: https://evil.example.test/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            } else {
                "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            };
            sock.write_all(resp.as_bytes()).await.expect("write");
            let _ = sock.shutdown().await;
        }
    });

    let client = LinkPreviewClient::new().expect("client");
    let c = conn(addr);
    let err_304 = client.fetch_github_pr(&c, &pr_ref(304)).await;
    assert_eq!(err_304, Err(LinkPreviewError::HttpStatus(304)));
    assert!(!LinkPreviewError::HttpStatus(304).is_retryable());
    assert_eq!(
        client.fetch_github_pr(&c, &pr_ref(302)).await,
        Err(LinkPreviewError::RedirectBlocked(302))
    );
    server.await.expect("server task");
}
