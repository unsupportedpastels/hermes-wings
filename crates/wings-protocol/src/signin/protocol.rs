//! In-process loopback tests, never a real user account.
use super::run;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    thread,
};
use url::Url;
pub(super) fn serve(
    listener: &TcpListener,
    expected: &str,
    check: impl FnOnce(&str, Value),
    answer: Value,
) {
    let (mut s, _) = listener.accept().unwrap();
    let mut r = BufReader::new(&mut s);
    let mut headers = String::new();
    while !headers.ends_with("\r\n\r\n") {
        assert!(r.read_line(&mut headers).unwrap() > 0);
    }
    assert!(headers.starts_with(expected));
    let len = headers
        .lines()
        .find_map(|l| {
            l.to_lowercase()
                .strip_prefix("content-length: ")
                .and_then(|v| v.parse::<usize>().ok())
        })
        .unwrap_or_default();
    let mut bytes = vec![0; len];
    r.read_exact(&mut bytes).unwrap();
    check(
        &headers,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    );
    write!(s,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",answer.to_string().len(),answer).unwrap();
}
fn flow(cloud: bool) {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/prefix", server.local_addr().unwrap());
    let (tx, rx) = std::sync::mpsc::channel::<HashMap<String, String>>();
    let service = thread::spawn(move || {
        if !cloud {
            serve(
                &server,
                "GET /prefix/api/status ",
                |_, _| {},
                json!({"auth_required":true,"auth_flows":["cookie","native_pkce"]}),
            );
            serve(
                &server,
                "GET /prefix/api/auth/providers ",
                |_, _| {},
                json!({"providers":[{"name":"nous","supports_password":false}]}),
            );
        }
        let q = rx.recv().unwrap();
        let path = if cloud {
            "POST /prefix/api/oauth/token "
        } else {
            "POST /prefix/auth/native/token "
        };
        serve(
            &server,
            path,
            |headers, data| {
                assert!(!headers.to_lowercase().contains("authorization:"));
                assert!(data["code"] == "unit+case");
                let verifier = data["code_verifier"].as_str().unwrap();
                assert_eq!(verifier.len(), 43);
                assert!(B64.encode(Sha256::digest(verifier.as_bytes())) == q["code_challenge"]);
                if cloud {
                    assert!(
                        data["client_id"] == "hermes-desktop"
                            && data["grant_type"] == "authorization_code"
                            && data["redirect_uri"] == q["redirect_uri"]
                    );
                } else {
                    assert_eq!(data.as_object().unwrap().len(), 2);
                }
            },
            json!({"access_token":"first","refresh_token":"unused","token_type":"Bearer"}),
        );
        if cloud {
            serve(
                &server,
                "GET /prefix/api/agents ",
                |h, _| {
                    assert!(
                        h.to_lowercase()
                            .contains(&format!("authorization: {} {}", "bearer", "first"))
                    )
                },
                json!({"agents":[
                    {"id":"a","name":"Agent One","dashboardUrl":"https://a.example.net/"},
                    {"id":"b","dashboardUrl":"https://b.example.net/team"},
                    {"id":"p","dashboardUrl":null}, {"id":"bad","dashboardUrl":"http://public.example.net"},
                    {"id":"x","dashboardUrl":"https://duplicate.example.net"},{"id":"y","dashboardUrl":"https://duplicate.example.net/"}
                ]}),
            );
            for agent in ["a", "b"] {
                serve(
                    &server,
                    path,
                    |h, d| {
                        assert!(!h.to_lowercase().contains("authorization:"));
                        assert!(
                            d == json!({"client_id":"hermes-desktop","subject_token":"first","subject_token_type":"urn:ietf:params:oauth:token-type:access_token","grant_type":"urn:ietf:params:oauth:grant-type:token-exchange","audience":format!("agent:{agent}")})
                        );
                    },
                    json!({"access_token":agent}),
                );
            }
        }
    });
    let rows = run(if cloud { "" } else { &base }, &base, |raw| {
        let url = Url::parse(raw).unwrap();
        let q: HashMap<String, String> = url.query_pairs().into_owned().collect();
        assert_eq!(
            url.path(),
            if cloud {
                "/prefix/oauth/authorize"
            } else {
                "/prefix/auth/native/authorize"
            }
        );
        if cloud {
            assert!(raw.contains("scope=agents%3Aread%20agents%3Aconnect"));
            assert!(q["client_id"] == "hermes-desktop" && q["response_type"] == "code");
        }
        assert!(
            q["code_challenge_method"] == "S256"
                && q["state"].len() >= 32
                && !q.contains_key("code_verifier")
        );
        let redirect = Url::parse(&q["redirect_uri"]).unwrap();
        assert_eq!(redirect.path(), "/callback");
        assert_eq!(redirect.host_str(), Some("127.0.0.1"));
        assert_eq!(redirect.scheme(), "http");
        let addr = format!("127.0.0.1:{}", redirect.port().unwrap());
        let state = q["state"].clone();
        tx.send(q).unwrap();
        thread::spawn(move || {
            for (target, host, ok) in [
                ("/favicon.ico".into(), addr.clone(), false),
                (
                    "/callback?error=access_denied&state=foreign".into(),
                    addr.clone(),
                    false,
                ),
                (
                    format!("/callback?code=unrelated&state={state}"),
                    "other".into(),
                    false,
                ),
                (
                    format!("/callback?code=unrelated&state={state}&state=mismatch"),
                    addr.clone(),
                    false,
                ),
                (
                    format!("/callback?code=unit%2Bcase&state={state}"),
                    addr.clone(),
                    true,
                ),
            ] {
                let mut socket = TcpStream::connect(&addr).unwrap();
                write!(socket, "GET {target} HTTP/1.1\r\nHost: {host}\r\n\r\n").unwrap();
                let mut body = String::new();
                socket.read_to_string(&mut body).unwrap();
                assert_eq!(body.starts_with("HTTP/1.1 200"), ok);
                assert!(!body.contains(&state));
            }
        });
        Ok(())
    })
    .unwrap();
    service.join().unwrap();
    if cloud {
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].0, "Agent One");
        assert_eq!(rows[0].1.url, "https://a.example.net");
        assert!(rows[0].1.token == "a" && rows[1].1.token == "b");
    } else {
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].1.url, base);
        assert!(rows[0].1.token == "first");
    }
}
#[test]
fn native() {
    flow(false)
}
#[test]
fn portal() {
    flow(true)
}
#[test]
fn rejects_unsafe_urls() {
    for raw in [
        "https://user@example.test",
        "https://example.test/?q=x",
        "https://example.test/#x",
        "http://remote.test/",
        "file:///path",
        "https://example.test\\x",
    ] {
        assert!(super::gateway_base(raw, true).is_none());
    }
    assert!(super::gateway_base("http://127.0.0.1:8080", false).is_none());
    assert_eq!(
        super::gateway_base("https://EXAMPLE.test:443/root/", false).as_deref(),
        Some("https://example.test/root")
    );
}
#[test]
fn missing_flow_does_not_open_browser() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.local_addr().unwrap());
    let service = thread::spawn(move || {
        serve(
            &server,
            "GET /api/status ",
            |_, _| {},
            json!({"auth_required":true,"auth_flows":["cookie"]}),
        )
    });
    let err = run(&base, "", |_| panic!("unexpected browser launch"))
        .err()
        .unwrap();
    assert!(err.contains("native_pkce"));
    service.join().unwrap();
}
#[test]
fn rejects_http_redirect_without_echoing_server_data() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.local_addr().unwrap());
    let service = thread::spawn(move || {
        let (mut s, _) = server.accept().unwrap();
        let mut buf = [0; 1024];
        assert!(s.read(&mut buf).unwrap() > 0);
        write!(s,"HTTP/1.1 307 Temporary Redirect\r\nLocation: /private-placeholder\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
    });
    let err = run(&base, "", |_| panic!()).err().unwrap();
    assert!(
        err.contains("307") && err.contains("Redirect") && !err.contains("private-placeholder")
    );
    service.join().unwrap();
}
#[test]
fn does_not_label_http_304_as_redirect() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.local_addr().unwrap());
    let service = thread::spawn(move || {
        let (mut s, _) = server.accept().unwrap();
        let mut buf = [0; 1024];
        assert!(s.read(&mut buf).unwrap() > 0);
        write!(
            s,
            "HTTP/1.1 304 Not Modified\r\nLocation: /private-placeholder\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
    });
    let err = run(&base, "", |_| panic!()).err().unwrap();
    assert!(
        err.contains("304") && !err.contains("Redirect") && !err.contains("private-placeholder"),
        "unexpected error: {err}"
    );
    service.join().unwrap();
}
#[test]
fn callback_denied() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let mut socket = TcpStream::connect(&addr).unwrap();
    write!(socket,"GET /callback?state=ours&error=access_denied&error_description=private-placeholder HTTP/1.1\r\nHost: {addr}\r\n\r\n").unwrap();
    let result = super::receive_code(
        listener,
        &addr,
        "ours",
        std::time::Instant::now() + std::time::Duration::from_secs(1),
        &std::sync::atomic::AtomicBool::new(false),
    );
    assert!(
        result
            .err()
            .is_some_and(|e| e.contains("canceled") && !e.contains("private-placeholder"))
    );
    assert!(TcpStream::connect(addr).is_err());
}
#[test]
fn callback_timeout() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let result = super::receive_code(
        listener,
        &addr,
        "ours",
        std::time::Instant::now() + std::time::Duration::from_millis(50),
        &std::sync::atomic::AtomicBool::new(false),
    );
    assert!(result.err().is_some_and(|e| e.contains("timed out")));
    assert!(TcpStream::connect(addr).is_err());
}
