//! Allowlist validation and capture for forwarded HTTP proxy headers.
//!
//! Enforces strict request/response header allowlists, control-byte rejection,
//! value length caps (`<= 1024` bytes), and entry count caps (`<= 16` headers)
//! independently of upstream callers.

use reqwest::RequestBuilder;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

use super::ProxyError;

const MAX_SCOPE_HEADER_LEN: usize = 256;
const MAX_EXTRA_HEADERS: usize = 16;
const MAX_EXTRA_HEADER_VALUE_LEN: usize = 1024;
const RESERVED_HDRS: &str = "host|origin|content-length|transfer-encoding|accept-encoding|\
connection|upgrade|proxy-connection|proxy-authorization|proxy-authenticate|keep-alive|te|trailer|\
authorization|cookie|x-hermes-session-token|x-hermes-profile|x-hermes-connection-id|\
x-hermes-gateway-ticket";

const ALLOWED_REQUEST_HEADERS: [&str; 7] = [
    "accept",
    "accept-language",
    "cache-control",
    "if-none-match",
    "if-modified-since",
    "range",
    "x-requested-with",
];

const ALLOWED_RESPONSE_HEADERS: [&str; 5] = [
    "etag",
    "last-modified",
    "content-range",
    "accept-ranges",
    "cache-control",
];

fn has_forbidden_ctrl(raw: &str) -> bool {
    raw.bytes().any(|b| (b < 0x20 && b != b'\t') || b == 0x7f)
        || raw.chars().any(|c| c != '\t' && c.is_control())
}

fn canonical_request_header(name: &str) -> Option<&'static str> {
    ALLOWED_REQUEST_HEADERS
        .iter()
        .copied()
        .find(|&allowed| name.eq_ignore_ascii_case(allowed))
}

pub(crate) fn is_reserved_runtime_header(name: &str) -> bool {
    let lo = name.to_ascii_lowercase();
    lo.starts_with("sec-fetch-") || RESERVED_HDRS.split('|').any(|h| h == lo)
}

pub(super) fn validate_scope_header(
    raw: Option<&str>,
    err_msg: &'static str,
) -> Result<Option<HeaderValue>, ProxyError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    if raw.len() > MAX_SCOPE_HEADER_LEN
        || raw.bytes().any(|b| b < 0x20 || b == 0x7f)
        || raw.chars().any(char::is_control)
    {
        return Err(ProxyError::InvalidRequest(err_msg));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    HeaderValue::from_str(trimmed)
        .map(Some)
        .map_err(|_| ProxyError::InvalidRequest(err_msg))
}

/// Filters caller-supplied request headers to the 7 allowlisted proxy headers
/// (excluding `content-type`, which rides on [`super::ProxyRequest::content_type`]).
///
/// Names are normalized to lowercase. Entries with disallowed names, control
/// bytes (other than `\t`), non-ASCII values, empty trimmed values, or raw
/// values over 1024 bytes are dropped, and at most 16 headers are returned.
pub fn filter_request_extra_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (name, value) in headers {
        if out.len() >= MAX_EXTRA_HEADERS {
            break;
        }
        let Some(canon) = canonical_request_header(name) else {
            continue;
        };
        if value.len() > MAX_EXTRA_HEADER_VALUE_LEN || has_forbidden_ctrl(value) {
            continue;
        }
        let trimmed = value.trim();
        if trimmed.is_empty() || HeaderValue::from_str(trimmed).is_err() {
            continue;
        }
        out.push((canon.to_owned(), trimmed.to_owned()));
    }
    out
}

pub(super) fn prepare_request_headers(
    headers: &[(String, String)],
) -> Result<Vec<(HeaderName, HeaderValue)>, ProxyError> {
    let mut out = Vec::new();
    for (name, value) in headers {
        if name.chars().any(char::is_control) || has_forbidden_ctrl(value) {
            return Err(ProxyError::InvalidRequest(
                "extra header contains forbidden control byte",
            ));
        }
        let Some(canon) = canonical_request_header(name) else {
            continue;
        };
        if value.len() > MAX_EXTRA_HEADER_VALUE_LEN {
            return Err(ProxyError::InvalidRequest("extra header value too long"));
        }
        let trimmed = value.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed = HeaderValue::from_str(trimmed)
            .map_err(|_| ProxyError::InvalidRequest("invalid extra header value"))?;
        if out.len() < MAX_EXTRA_HEADERS {
            out.push((HeaderName::from_static(canon), parsed));
        }
    }
    Ok(out)
}

pub(super) fn apply_request_headers(
    mut builder: RequestBuilder,
    headers: &[(HeaderName, HeaderValue)],
) -> RequestBuilder {
    for (name, value) in headers {
        builder = builder.header(name, value);
    }
    builder
}

pub(super) fn collect_response_headers(headers: &HeaderMap) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (name, value) in headers {
        if out.len() >= MAX_EXTRA_HEADERS {
            break;
        }
        let lower = name.as_str();
        if !ALLOWED_RESPONSE_HEADERS.contains(&lower) {
            continue;
        }
        let Ok(raw) = value.to_str() else {
            continue;
        };
        if raw.len() > MAX_EXTRA_HEADER_VALUE_LEN || has_forbidden_ctrl(raw) {
            continue;
        }
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        out.push((lower.to_owned(), trimmed.to_owned()));
    }
    out
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::http_proxy::tests::cli;
    use crate::http_proxy::{ProxyError, ProxyRequest};

    fn hdrs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|&(k, v)| (k.to_owned(), v.to_owned()))
            .collect()
    }

    fn spawn_raw_cap(responses: Vec<&'static [u8]>) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let captured = Arc::new(Mutex::new(Vec::new()));
        let cap_clone = Arc::clone(&captured);
        std::thread::spawn(move || {
            for raw_resp in responses {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                while let Ok(n) = stream.read(&mut tmp) {
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                cap_clone
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buf).into_owned());
                let _ = stream.write_all(raw_resp);
                let _ = stream.flush();
            }
        });
        (base, captured)
    }

    #[test]
    fn forwards_if_none_match_to_304_and_range_to_206_with_response_headers() {
        let r304: &'static [u8] = b"HTTP/1.1 304 Not Modified\r\n\
            ETag: \"v1\"\r\n\
            Cache-Control: private, max-age=60\r\n\
            Last-Modified: Wed, 21 Oct 2015 07:28:00 GMT\r\n\
            Set-Cookie: sid=drop\r\n\
            X-Internal: secret\r\n\
            Connection: close\r\n\r\n";
        let r206: &'static [u8] = b"HTTP/1.1 206 Partial Content\r\n\
            Content-Type: application/octet-stream\r\n\
            Content-Range: bytes 0-3/10\r\n\
            Accept-Ranges: bytes\r\n\
            Content-Length: 4\r\n\
            Connection: close\r\n\r\nabcd";
        let (base, cap) = spawn_raw_cap(vec![r304, r206]);
        let client = cli(&base, "", false);

        let req304 = ProxyRequest {
            method: "GET".into(),
            path: "/api/blob".into(),
            extra_headers: hdrs(&[("If-None-Match", "\"v1\"")]),
            ..Default::default()
        };
        let resp304 = client.forward(&req304).unwrap();
        assert_eq!(resp304.status, 304);
        assert!(resp304.body.is_empty());
        assert!(
            resp304
                .extra_headers
                .contains(&("etag".into(), "\"v1\"".into()))
        );
        assert!(
            resp304
                .extra_headers
                .contains(&("cache-control".into(), "private, max-age=60".into()))
        );
        assert!(resp304.extra_headers.contains(&(
            "last-modified".into(),
            "Wed, 21 Oct 2015 07:28:00 GMT".into()
        )));
        assert_eq!(resp304.extra_headers.len(), 3);

        let req206 = ProxyRequest {
            method: "GET".into(),
            path: "/api/blob".into(),
            extra_headers: hdrs(&[("Range", "bytes=0-3")]),
            ..Default::default()
        };
        let resp206 = client.forward(&req206).unwrap();
        assert_eq!(resp206.status, 206);
        assert_eq!(resp206.content_type, "application/octet-stream");
        assert_eq!(resp206.body, b"abcd");
        assert!(
            resp206
                .extra_headers
                .contains(&("content-range".into(), "bytes 0-3/10".into()))
        );
        assert!(
            resp206
                .extra_headers
                .contains(&("accept-ranges".into(), "bytes".into()))
        );

        let seen = cap.lock().unwrap();
        assert!(
            seen[0]
                .to_ascii_lowercase()
                .contains("if-none-match: \"v1\"\r\n")
        );
        assert!(
            seen[1]
                .to_ascii_lowercase()
                .contains("range: bytes=0-3\r\n")
        );
    }

    #[test]
    fn strips_blocked_and_colliding_headers_and_rejects_control_bytes() {
        let ok: &'static [u8] =
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
        let (base, cap) = spawn_raw_cap(vec![ok]);
        let client = cli(&base, "", false);
        let req = ProxyRequest {
            method: "POST".into(),
            path: "/api/items".into(),
            content_type: Some("application/json".into()),
            extra_headers: hdrs(&[
                ("Accept", "application/json,\ttext/plain"),
                ("Accept-Language", "en-US"),
                ("Cache-Control", "no-cache"),
                ("If-None-Match", "\"v2\""),
                ("If-Modified-Since", "Wed, 21 Oct 2015 07:28:00 GMT"),
                ("Range", "bytes=0-7"),
                ("X-Requested-With", "fetch"),
                ("Content-Type", "text/plain"),
                ("Cookie", "sid=smuggled"),
                ("Authorization", "Basic smuggled"),
                ("Host", "evil.example"),
                ("X-Forwarded-For", "203.0.113.9"),
            ]),
            body: b"{}".to_vec(),
            ..Default::default()
        };
        assert_eq!(client.forward(&req).unwrap().status, 200);
        let head = cap.lock().unwrap()[0].to_ascii_lowercase();
        for expected in [
            "content-type: application/json\r\n",
            "accept: application/json,\ttext/plain\r\n",
            "accept-language: en-us\r\n",
            "cache-control: no-cache\r\n",
            "if-none-match: \"v2\"\r\n",
            "if-modified-since: wed, 21 oct 2015 07:28:00 gmt\r\n",
            "range: bytes=0-7\r\n",
            "x-requested-with: fetch\r\n",
        ] {
            assert!(head.contains(expected), "missing {expected:?} in {head}");
        }
        for forbidden in [
            "text/plain\r\n",
            "cookie:",
            "smuggled",
            "evil.example",
            "203.0.113.9",
            "x-forwarded-for:",
        ] {
            if forbidden == "text/plain\r\n" {
                assert!(!head.contains("content-type: text/plain\r\n"), "{head}");
            } else {
                assert!(!head.contains(forbidden), "leaked {forbidden} in {head}");
            }
        }

        // Control bytes in values or names are rejected before dialing any socket.
        let offline = cli("http://127.0.0.1:1", "", false);
        for (k, v) in [
            ("Accept", "ok\r\nX-Injected: 1"),
            ("If-None-Match", "\"v1\"\n"),
            ("Range", "bytes=0-1\r"),
            ("Accept", "ok\0tail"),
            ("Accept", "ok\x01"),
            ("Accept", "ok\x7f"),
            ("Cookie", "a=1\r\nX-Injected: 1"),
            ("Accept\r\n", "ok"),
        ] {
            let bad = ProxyRequest {
                method: "GET".into(),
                path: "/api/items".into(),
                extra_headers: hdrs(&[(k, v)]),
                ..Default::default()
            };
            assert!(
                matches!(offline.forward(&bad), Err(ProxyError::InvalidRequest(_))),
                "expected InvalidRequest for ({k:?}, {v:?})"
            );
        }

        // Value length cap (1024 allowed, 1025 rejected) and count cap (16).
        let exact = "a".repeat(MAX_EXTRA_HEADER_VALUE_LEN);
        let over = "a".repeat(MAX_EXTRA_HEADER_VALUE_LEN + 1);
        assert_eq!(
            prepare_request_headers(&hdrs(&[("Accept", &exact)]))
                .unwrap()
                .len(),
            1
        );
        assert!(matches!(
            prepare_request_headers(&hdrs(&[("Accept", &over)])),
            Err(ProxyError::InvalidRequest(_))
        ));
        let many: Vec<(String, String)> = (0..20)
            .map(|i| ("Accept".to_owned(), format!("application/x-v{i}")))
            .collect();
        assert_eq!(prepare_request_headers(&many).unwrap().len(), 16);
        assert_eq!(filter_request_extra_headers(&many).len(), 16);

        let mut map = HeaderMap::new();
        map.append("etag", HeaderValue::from_str(&over).unwrap());
        for i in 0..20 {
            map.append(
                "cache-control",
                HeaderValue::from_str(&format!("max-age={i}")).unwrap(),
            );
        }
        assert_eq!(collect_response_headers(&map).len(), 16);
    }

    #[test]
    fn runtime_headers_block_cross_mode_auth_and_hop_by_hop_headers() {
        use crate::credentials::{
            StoredRecord, clear_runtime_record, deny_os_keychain, sync_runtime_record,
        };
        deny_os_keychain();
        for name in [
            "Connection",
            "Upgrade",
            "Proxy-Connection",
            "Proxy-Authorization",
            "Authorization",
            "Cookie",
            "cookie",
            "X-Hermes-Session-Token",
            "X-Hermes-Profile",
            "X-Hermes-Connection-Id",
            "X-Hermes-Gateway-Ticket",
            "x-hermes-gateway-ticket",
            "Keep-Alive",
            "Proxy-Authenticate",
            "TE",
            "Trailer",
            "Sec-Fetch-Mode",
        ] {
            assert!(is_reserved_runtime_header(name), "must block {name}");
        }
        assert!(!is_reserved_runtime_header("CF-Access-Client-Id"));

        let ok: &'static [u8] =
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
        let (base, cap) = spawn_raw_cap(vec![ok, ok, ok]);
        let auth_hdr = "Authorization".to_owned();
        let bearer_val = format!("{} stale-auth-val", "Bearer");
        sync_runtime_record(
            &base,
            &StoredRecord {
                headers: vec![
                    ("CF-Access-Client-Id".into(), "cid-keep".into()),
                    ("Cookie".into(), "sid=stale-cookie-val".into()),
                    ("X-Hermes-Session-Token".into(), "stale-sess-val".into()),
                    (auth_hdr, bearer_val),
                    ("Proxy-Connection".into(), "keep-alive".into()),
                    ("Proxy-Authorization".into(), "Basic cHJveHk=".into()),
                    ("Proxy-Authenticate".into(), "Basic".into()),
                    ("Keep-Alive".into(), "timeout=5".into()),
                    ("TE".into(), "trailers".into()),
                    ("Trailer".into(), "Expires".into()),
                    ("X-Hermes-Gateway-Ticket".into(), "stale-gw-ticket".into()),
                ],
                ..Default::default()
            },
        );
        let req = ProxyRequest {
            method: "GET".into(),
            path: "/api/status".into(),
            ..Default::default()
        };
        assert_eq!(
            cli(&base, "oauth-tok", true).forward(&req).unwrap().status,
            200
        );
        assert_eq!(
            cli(&base, "sess-tok", false).forward(&req).unwrap().status,
            200
        );
        assert_eq!(cli(&base, "", false).forward(&req).unwrap().status, 200);
        clear_runtime_record(&base);

        let seen = cap.lock().unwrap();
        let (h_oauth, h_sess, h_anon) = (
            seen[0].to_ascii_lowercase(),
            seen[1].to_ascii_lowercase(),
            seen[2].to_ascii_lowercase(),
        );
        assert!(h_oauth.contains("cf-access-client-id: cid-keep\r\n"));
        assert!(!h_oauth.contains("stale-sess-val"));
        assert!(!h_oauth.contains("stale-auth-val"));
        assert!(!h_oauth.contains("proxy-connection:"));
        assert!(!h_oauth.contains("proxy-authorization:"));
        assert!(!h_oauth.contains("proxy-authenticate:"));
        assert!(!h_oauth.contains("keep-alive:"));
        assert!(!h_oauth.contains("te:"));
        assert!(!h_oauth.contains("trailer:"));
        assert!(!h_oauth.contains("x-hermes-gateway-ticket:"));
        assert!(!h_oauth.contains("stale-gw-ticket"));
        assert!(!h_sess.contains("stale-auth-val"));
        assert!(h_sess.contains("x-hermes-session-token: sess-tok\r\n"));
        assert!(!h_anon.contains("stale-sess-val"));
        assert!(!h_anon.contains("stale-auth-val"));
        for h in [&h_oauth, &h_sess, &h_anon] {
            assert!(!h.contains("cookie:") && !h.contains("stale-cookie-val"));
        }
    }

    #[tokio::test]
    async fn link_preview_client_strips_reserved_and_cross_mode_runtime_headers() {
        use crate::api::Connection;
        use crate::credentials::{
            StoredRecord, clear_runtime_record, deny_os_keychain, sync_runtime_record,
        };
        use crate::link_previews::{LinkPreviewClient, parse_github_pr_url};
        deny_os_keychain();
        let body = br#"{"owner":"acme","repo":"app","number":7,"state":"open","title":"ok"}"#;
        let ok: &'static [u8] = Box::leak(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                std::str::from_utf8(body).unwrap()
            )
            .into_bytes()
            .into_boxed_slice(),
        );
        let (base, cap) = spawn_raw_cap(vec![ok]);
        sync_runtime_record(
            &base,
            &StoredRecord {
                headers: vec![
                    ("CF-Access-Client-Id".into(), "cid-lp".into()),
                    ("X-Hermes-Session-Token".into(), "stale-lp-sess".into()),
                    (
                        "Authorization".into(),
                        format!("{} stale-lp-auth", "Bearer"),
                    ),
                    ("Proxy-Connection".into(), "keep-alive".into()),
                    ("Proxy-Authorization".into(), "Basic cHJveHk=".into()),
                    ("Connection".into(), "upgrade".into()),
                    ("Upgrade".into(), "h2c".into()),
                    ("Sec-Fetch-Site".into(), "same-origin".into()),
                    ("X-Hermes-Profile".into(), "spoof-prof".into()),
                    ("X-Hermes-Connection-Id".into(), "spoof-cid".into()),
                ],
                ..Default::default()
            },
        );
        let conn = Connection {
            url: base.clone(),
            token: "oauth-lp-tok".into(),
            oauth: true,
            profile: "default".into(),
        };
        let pr = parse_github_pr_url("https://github.com/acme/app/pull/7").unwrap();
        let got = LinkPreviewClient::new()
            .unwrap()
            .fetch_github_pr(&conn, &pr)
            .await
            .unwrap();
        clear_runtime_record(&base);
        assert_eq!(got.number, 7);
        let head = cap.lock().unwrap()[0].to_ascii_lowercase();
        assert!(head.contains("cf-access-client-id: cid-lp\r\n"));
        for bad in [
            "stale-lp-sess",
            "stale-lp-auth",
            "proxy-connection:",
            "proxy-authorization:",
            "upgrade:",
            "sec-fetch-site:",
            "x-hermes-profile:",
            "x-hermes-connection-id:",
            "h2c",
        ] {
            assert!(!head.contains(bad), "leaked {bad} in {head}");
        }
    }

    #[test]
    fn prepare_request_headers_rejects_control_chars_in_names_and_allows_tab_in_values() {
        for name in [
            "Accept\t",
            "\tAccept",
            "Ac\tcept",
            "X-Custom\t",
            "Accept\u{0085}",
            "Accept\x7f",
        ] {
            assert!(
                matches!(
                    prepare_request_headers(&hdrs(&[(name, "text/plain")])),
                    Err(ProxyError::InvalidRequest(_))
                ),
                "expected InvalidRequest for header name {name:?}"
            );
        }
        let ok = prepare_request_headers(&hdrs(&[("Accept", "application/json,\ttext/plain")]))
            .expect("tab inside header value must remain allowed");
        assert_eq!(ok.len(), 1);
        assert_eq!(ok[0].0.as_str(), "accept");
        assert_eq!(ok[0].1.to_str().unwrap(), "application/json,\ttext/plain");
        for ticket in ["x-hermes-gateway-ticket", "X-Hermes-Gateway-Ticket"] {
            assert!(is_reserved_runtime_header(ticket));
            assert!(crate::http_proxy::is_reserved_runtime_header(ticket));
        }
    }

    struct RejectDns(std::sync::atomic::AtomicUsize);

    impl reqwest::dns::Resolve for RejectDns {
        fn resolve(&self, _name: reqwest::dns::Name) -> reqwest::dns::Resolving {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(std::future::ready(Err(std::io::Error::other(
                "dns lookup blocked in test",
            )
            .into())))
        }
    }

    fn spawn_ok_on(listener: TcpListener) {
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf);
                let _ = s.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                );
            }
        });
    }

    #[tokio::test]
    async fn pin_localhost_loopback_bypasses_dns_and_supports_dual_stack() {
        use std::net::{Ipv4Addr, Ipv6Addr};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dbg = format!(
            "{:?}",
            crate::http_proxy::pin_localhost_loopback(reqwest::Client::builder())
        );
        assert!(
            dbg.contains("localhost") && dbg.contains("127.0.0.1:0") && dbg.contains("[::1]:0")
        );

        let dns = Arc::new(RejectDns(AtomicUsize::new(0)));
        let client = crate::http_proxy::pin_localhost_loopback(
            reqwest::Client::builder()
                .no_proxy()
                .timeout(std::time::Duration::from_secs(3))
                .dns_resolver(Arc::clone(&dns)),
        )
        .build()
        .unwrap();

        let v4 = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let v4_port = v4.local_addr().unwrap().port();
        spawn_ok_on(v4);
        let r = client
            .get(format!("http://localhost:{v4_port}/"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(dns.0.load(Ordering::SeqCst), 0);

        if let Ok(v6) = TcpListener::bind((Ipv6Addr::LOCALHOST, 0))
            && let Ok(v6_port) = v6.local_addr().map(|a| a.port())
            && TcpListener::bind((Ipv4Addr::LOCALHOST, v6_port))
                .map(drop)
                .is_ok()
        {
            spawn_ok_on(v6);
            let r6 = client
                .get(format!("http://localhost:{v6_port}/"))
                .send()
                .await
                .unwrap();
            assert_eq!(r6.status(), 200);
            assert_eq!(dns.0.load(Ordering::SeqCst), 0);
        }

        assert!(client.get("http://blocked.invalid/").send().await.is_err());
        assert_eq!(dns.0.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn pin_localhost_loopback_blocking_bypasses_dns() {
        use std::net::Ipv4Addr;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dns = Arc::new(RejectDns(AtomicUsize::new(0)));
        let client = crate::http_proxy::pin_localhost_loopback_blocking(
            reqwest::blocking::Client::builder()
                .no_proxy()
                .timeout(std::time::Duration::from_secs(3))
                .dns_resolver(Arc::clone(&dns)),
        )
        .build()
        .unwrap();

        let v4 = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = v4.local_addr().unwrap().port();
        spawn_ok_on(v4);
        assert_eq!(
            client
                .get(format!("http://localhost:{port}/"))
                .send()
                .unwrap()
                .status(),
            200
        );
        assert_eq!(dns.0.load(Ordering::SeqCst), 0);
        assert!(client.get("http://blocked.invalid/").send().is_err());
        assert_eq!(dns.0.load(Ordering::SeqCst), 1);
    }
}
