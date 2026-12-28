use super::*;
use tokio::net::TcpStream;

async fn read_http_request(stream: &mut TcpStream) -> String {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let head_end = loop {
        let n = stream.read(&mut tmp).await.unwrap_or(0);
        if n == 0 {
            return String::from_utf8_lossy(&buf).into_owned();
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]);
    let cl: usize = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse().ok())
                .flatten()
        })
        .unwrap_or(0);
    while buf.len() < head_end + cl {
        let n = stream.read(&mut tmp).await.unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    String::from_utf8_lossy(&buf).into_owned()
}

async fn spawn_delayed(
    responses: Vec<(Duration, String, Vec<u8>)>,
) -> (u16, tokio::task::JoinHandle<Vec<String>>) {
    let ln = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = ln.local_addr().unwrap().port();
    let handle = tokio::spawn(async move {
        let mut reqs = Vec::new();
        for (delay, hdr, body) in responses {
            let Ok((mut s, _)) = ln.accept().await else {
                break;
            };
            reqs.push(read_http_request(&mut s).await);
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            let _ = s.write_all(hdr.as_bytes()).await;
            let _ = s.write_all(&body).await;
            let _ = s.shutdown().await;
        }
        reqs
    });
    (port, handle)
}

#[tokio::test]
async fn redirects_preserve_post_body_and_accept_only_on_307_and_308() {
    let client = loopback_client();
    let payload = br#"{"filters":[{"pageSize":1}],"flags":914}"#;
    let ok_resp = b"{\"ok\":true}".to_vec();

    for (code, reason, preserve) in [
        (301, "Moved Permanently", false),
        (302, "Found", false),
        (303, "See Other", false),
        (307, "Temporary Redirect", true),
        (308, "Permanent Redirect", true),
    ] {
        let (port, srv) = spawn_delayed(vec![
            (
                Duration::ZERO,
                format!(
                    "HTTP/1.1 {code} {reason}\r\nLocation: /next\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                ),
                vec![],
            ),
            (
                Duration::ZERO,
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    ok_resp.len()
                ),
                ok_resp.clone(),
            ),
        ])
        .await;
        let url = Url::parse(&format!("http://127.0.0.1:{port}/query")).unwrap();
        let spec = FetchSpec(
            Method::POST,
            url,
            Some(GALLERY_ACCEPT),
            Some(payload.to_vec()),
            1024,
            false,
        );
        let (_, body) =
            fetch_with_policy(&client, spec, loopback_validator, Duration::from_secs(5))
                .await
                .unwrap();
        assert_eq!(body, ok_resp);
        let reqs = srv.await.unwrap();
        assert_eq!(reqs.len(), 2, "status {code}");
        assert!(reqs[0].starts_with("POST /query "), "status {code}");
        let second = &reqs[1];
        let lower = second.to_ascii_lowercase();
        let req_body = second.split_once("\r\n\r\n").map_or("", |(_, b)| b);
        if preserve {
            assert!(second.starts_with("POST /next "), "status {code}: {second}");
            assert_eq!(req_body.as_bytes(), payload, "status {code}");
            assert!(
                lower.contains(&format!("accept: {}", GALLERY_ACCEPT.to_ascii_lowercase())),
                "status {code}: {second}"
            );
            assert!(
                lower.contains("content-type: application/json"),
                "status {code}: {second}"
            );
        } else {
            assert!(second.starts_with("GET /next "), "status {code}: {second}");
            assert!(req_body.is_empty(), "status {code}: {req_body:?}");
            assert!(
                !lower.contains(&GALLERY_ACCEPT.to_ascii_lowercase()),
                "status {code}: {second}"
            );
            assert!(!lower.contains("content-type:"), "status {code}: {second}");
        }
    }
}

#[tokio::test]
async fn fetch_themes_enforces_single_end_to_end_deadline() {
    assert!(FETCH_THEMES_TIMEOUT >= REQUEST_TIMEOUT);
    let client = loopback_client();
    let pkg = br#"{"contributes":{"themes":[{"label":"Light","uiTheme":"vs","path":"./t.json"}]}}"#;
    let theme = br#"{"name":"Light"}"#;
    let vsix = build_zip(&[
        ZipSpec::stored("extension/package.json", pkg),
        ZipSpec::stored("extension/t.json", theme),
    ]);

    // 1/100th scale of 9s + 12s under 20s per-request and 40s unified budget: succeeds.
    let (v_port, v_srv) = spawn_delayed(vec![(
        Duration::from_millis(120),
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            vsix.len()
        ),
        vsix.clone(),
    )])
    .await;
    let meta = json!({"results":[{"extensions":[{"displayName":"Light","versions":[{"files":[{"assetType":MARKETPLACE_VSIX_ASSET_TYPE,"source":format!("http://127.0.0.1:{v_port}/t.vsix")}]}]}]}]});
    let meta_bytes = serde_json::to_vec(&meta).unwrap();
    let (g_port, g_srv) = spawn_delayed(vec![(
        Duration::from_millis(90),
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            meta_bytes.len()
        ),
        meta_bytes,
    )])
    .await;
    let gallery = Url::parse(&format!("http://127.0.0.1:{g_port}/q")).unwrap();
    let res = fetch_themes_with(
        &client,
        gallery,
        "demo.light".into(),
        loopback_validator,
        Duration::from_millis(450),
        Duration::from_millis(250),
    )
    .await
    .unwrap();
    assert_eq!(res["extensionId"], "demo.light");
    assert_eq!(res["themes"].as_array().unwrap().len(), 1);
    let _ = (g_srv.await, v_srv.await);

    // Two phases each under per-request cap (250ms), combined (140+140=280ms) > unified cap (200ms).
    let (v2_port, v2_srv) = spawn_delayed(vec![(
        Duration::from_millis(140),
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            vsix.len()
        ),
        vsix,
    )])
    .await;
    let meta2 = json!({"results":[{"extensions":[{"displayName":"Light","versions":[{"files":[{"assetType":MARKETPLACE_VSIX_ASSET_TYPE,"source":format!("http://127.0.0.1:{v2_port}/t.vsix")}]}]}]}]});
    let meta2_bytes = serde_json::to_vec(&meta2).unwrap();
    let (g2_port, g2_srv) = spawn_delayed(vec![(
        Duration::from_millis(140),
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            meta2_bytes.len()
        ),
        meta2_bytes,
    )])
    .await;
    let gallery2 = Url::parse(&format!("http://127.0.0.1:{g2_port}/q")).unwrap();
    let err = fetch_themes_with(
        &client,
        gallery2,
        "demo.light".into(),
        loopback_validator,
        Duration::from_millis(200),
        Duration::from_millis(250),
    )
    .await
    .unwrap_err();
    assert_eq!(err, MarketplaceError::Timeout);
    g2_srv.abort();
    v2_srv.abort();
}
