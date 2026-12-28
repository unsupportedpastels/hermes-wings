use super::*;
use crate::credentials::{StoredRecord, clear_runtime_record, sync_runtime_record};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::thread::{JoinHandle, spawn};

/// Answers one request with `head` and `body`; the handle returns the request it got.
fn gateway(head: &'static str, body: &'static str) -> (String, JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let served = spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let (mut reader, mut request) =
            (BufReader::new(socket.try_clone().unwrap()), String::new());
        while !request.ends_with("\r\n\r\n") {
            reader.read_line(&mut request).unwrap();
        }
        let lower = request.to_ascii_lowercase();
        let size = lower
            .lines()
            .find_map(|l| l.strip_prefix("content-length: ")?.parse().ok())
            .unwrap_or(0);
        let mut sent = vec![0; size];
        reader.read_exact(&mut sent).unwrap();
        request.push_str(&String::from_utf8(sent).unwrap());
        write!(
            socket,
            "HTTP/1.1 {head}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        request
    });
    (base, served)
}

fn signed_in(login: &str) -> NativeTokenSet {
    NativeTokenSet {
        access_token: "acc".into(),
        refresh_token: "ref".into(),
        expires_at: 10,
        provider: "nous".into(),
        user_id: "u1".into(),
        login_id: login.into(),
    }
}

fn refresh(base: &str) -> NativeTokenSet {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let ask = crate::credentials::refresh_native_token_async(base, "ref", &[]);
    let mut fresh = runtime.block_on(ask).unwrap();
    fresh.continue_from(&signed_in("kept"));
    fresh
}

#[test]
fn a_refresh_takes_the_login_from_the_header_then_the_body_then_keeps_the_old_one() {
    let named = "200 OK\r\nX-Hermes-Login-Id: fresh\r\n";
    let plain = "200 OK\r\n";
    let in_body = r#"{"access_token":"new","login_id":"from-body"}"#;
    for (head, body, want) in [
        (named, r#"{"access_token":"new"}"#, "fresh"),
        (named, in_body, "fresh"),
        (plain, in_body, "from-body"),
        // A proxy dropped the header.
        (plain, r#"{"access_token":"new"}"#, "kept"),
    ] {
        let (base, served) = gateway(head, body);
        let got = refresh(&base);
        served.join().unwrap();
        assert_eq!(got.login_id, want, "{head} {body}");
        assert_eq!((&*got.refresh_token, &*got.user_id), ("ref", "u1"));
    }
}

#[test]
fn a_cloud_pass_does_not_inherit_the_login_it_replaces() {
    let mut pass = signed_in("");
    pass.provider = crate::signin::cloud::AGENT_PROVIDER.into();
    pass.continue_from(&signed_in("gateway-login"));
    assert_eq!(pass.login_id, "");
}

#[test]
fn sign_out_ends_the_named_login_at_the_gateway() {
    let (base, served) = gateway("200 OK\r\n", r#"{"revoked":true}"#);
    let record = StoredRecord {
        oauth: Some(signed_in("login-7")),
        headers: vec![("CF-Access-Client-Id".into(), "team".into())],
        ..Default::default()
    };
    sync_runtime_record(&base, &record);
    revoke_native_login(&format!("{base}/"));
    // The stored sign-in goes away right after; the request already has what it needs.
    clear_runtime_record(&base);
    let request = served.join().unwrap();
    assert!(request.starts_with("POST /auth/native/logout HTTP/1.1\r\n"));
    let lower = request.to_ascii_lowercase();
    assert!(lower.contains("cf-access-client-id: team"));
    let sent: Value = serde_json::from_str(request.split("\r\n\r\n").nth(1).unwrap()).unwrap();
    let want = json!({"token": "ref", "access_token": "acc", "login_id": "login-7"});
    assert_eq!(sent, want);
}

#[test]
fn a_redirected_sign_out_is_not_followed() {
    let (target, _never) = gateway("200 OK\r\n", r#"{"revoked":true}"#);
    let head: &'static str =
        Box::leak(format!("307 Moved\r\nLocation: {target}/x\r\n").into_boxed_str());
    let (base, served) = gateway(head, "");
    assert_eq!(revoke(&base, &signed_in("login-7"), &[]), None);
    served.join().unwrap();
}

#[test]
fn an_unnamed_login_is_not_sent_anywhere() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let mut cloud = signed_in("login-7");
    cloud.provider = crate::signin::cloud::AGENT_PROVIDER.into();
    for tokens in [signed_in(""), cloud] {
        let record = StoredRecord {
            oauth: Some(tokens),
            ..Default::default()
        };
        sync_runtime_record(&base, &record);
        revoke_native_login(&base);
    }
    std::thread::sleep(Duration::from_millis(50));
    assert!(listener.accept().is_err());
    clear_runtime_record(&base);
}
