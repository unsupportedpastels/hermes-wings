use super::*;
#[cfg(unix)]
use std::path::PathBuf;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
};

#[cfg(unix)]
#[test]
fn default_config_dir_rejects_unset_empty_relative_parent_and_never_uses_passwd() {
    let lookup = |xdg: Option<&str>, home: Option<&str>| {
        let xdg = xdg.map(std::ffi::OsString::from);
        let home = home.map(std::ffi::OsString::from);
        move |name: &str| match name {
            "XDG_CONFIG_HOME" => xdg.clone(),
            "HOME" => home.clone(),
            _ => None,
        }
    };
    assert_eq!(
        default_config_dir_with(false, lookup(Some("/tmp/xdg"), Some("/tmp/home"))),
        Some(PathBuf::from("/tmp/xdg/hermes-wings"))
    );
    assert_eq!(
        default_config_dir_with(false, lookup(Some("/tmp/xdg"), Some(""))),
        Some(PathBuf::from("/tmp/xdg/hermes-wings"))
    );
    for bad_xdg in [None, Some(""), Some("rel/xdg"), Some("/tmp/a/../b")] {
        assert_eq!(
            default_config_dir_with(false, lookup(bad_xdg, Some("/tmp/home"))),
            Some(PathBuf::from("/tmp/home/.config/hermes-wings")),
            "bad_xdg={bad_xdg:?}"
        );
    }
    for bad_home in [None, Some(""), Some("relative"), Some("/tmp/u/../other")] {
        assert_eq!(
            default_config_dir_with(false, lookup(None, bad_home)),
            None,
            "linux bad_home={bad_home:?}"
        );
        assert_eq!(
            default_config_dir_with(true, lookup(Some("/tmp/xdg"), bad_home)),
            None,
            "macos bad_home={bad_home:?}"
        );
    }
    assert_eq!(
        default_config_dir_with(false, lookup(Some("/tmp/a/../b"), Some("/tmp/c/../d"))),
        None
    );
    assert_eq!(
        default_config_dir_with(true, lookup(Some("/tmp/xdg"), Some("/Users/dev"))),
        Some(PathBuf::from(
            "/Users/dev/Library/Application Support/hermes-wings"
        ))
    );
    assert!(os_keychain_denied());
    assert!(CredentialStore::open_default().dir().is_none());
}

#[test]
fn validate_config_root_rejects_empty_relative_and_parent_dir() {
    use std::ffi::OsStr;
    assert_eq!(validate_config_root(None), None);
    for bad in ["", "rel", "a/b", "/tmp/../etc", ".."] {
        assert_eq!(validate_config_root(Some(OsStr::new(bad))), None, "{bad:?}");
    }
    #[cfg(unix)]
    assert_eq!(
        validate_config_root(Some(OsStr::new("/tmp/ok"))),
        Some(PathBuf::from("/tmp/ok"))
    );
}

#[tokio::test]
async fn refresh_rejects_unsafe_urls_and_strips_reserved_runtime_headers() {
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    silent.set_nonblocking(true).unwrap();
    let base_silent = format!("http://{}", silent.local_addr().unwrap());
    let silent_backslash = format!("{base_silent}\\evil");
    let silent_query = format!("{base_silent}?q=1");
    let with_creds = format!("https://{}:{}@gw.example.test", "u", "p");
    for bad in [
        "http://remote.example.test",
        "http://remote.example.test:8642",
        "https://gw.example.test\\evil",
        "https://gw.example.test\r\n/x",
        "https://gw.example.test/a\x01b",
        "https://gw.example.test?q=1",
        "https://gw.example.test#frag",
        "file:///etc/passwd",
        silent_backslash.as_str(),
        silent_query.as_str(),
        with_creds.as_str(),
    ] {
        assert!(
            matches!(
                refresh_native_token_async(bad, "valid-ref", &[]).await,
                Err(RefreshError::Transport(_))
            ),
            "expected reject for {bad:?}"
        );
    }
    assert!(matches!(
        silent.accept(),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock
    ));

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let mut r = BufReader::new(&mut s);
        let mut hdrs = String::new();
        while !hdrs.ends_with("\r\n\r\n") {
            r.read_line(&mut hdrs).unwrap();
        }
        let len = hdrs
            .lines()
            .find_map(|l| {
                l.to_ascii_lowercase()
                    .strip_prefix("content-length: ")?
                    .parse::<usize>()
                    .ok()
            })
            .unwrap_or(0);
        r.read_exact(&mut vec![0; len]).unwrap();
        let body =
            r#"{"access_token":"acc-hdr","refresh_token":"ref-hdr","expires_at":2500000000}"#;
        let _ = write!(
            s,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        hdrs
    });
    let hdrs = vec![
        ("Authorization".into(), format!("{} stale-a", "Bearer")),
        ("Cookie".into(), "sid=stale-c".into()),
        ("Origin".into(), "https://spoof.example.test".into()),
        ("Content-Type".into(), "text/plain".into()),
        ("Proxy-Connection".into(), "keep-alive".into()),
        ("Proxy-Authorization".into(), "Basic cHJveHk=".into()),
        ("Connection".into(), "upgrade".into()),
        ("Upgrade".into(), "h2c".into()),
        ("X-Hermes-Session-Token".into(), "stale-sess".into()),
        ("X-Hermes-Profile".into(), "spoof-prof".into()),
        ("X-Hermes-Connection-Id".into(), "spoof-cid".into()),
        ("X-Hermes-Gateway-Ticket".into(), "spoof-tkt".into()),
        ("Sec-Fetch-Site".into(), "cross-site".into()),
        ("CF-Access-Client-Id".into(), "cid-kept".into()),
    ];
    let res = refresh_native_token_async(&base, "valid-ref", &hdrs)
        .await
        .expect("refresh ok");
    assert_eq!(res.access_token, "acc-hdr");
    let seen = server.join().unwrap().to_ascii_lowercase();
    assert!(seen.contains("cf-access-client-id: cid-kept\r\n"));
    for forbidden in [
        "stale-a",
        "stale-c",
        "spoof.example.test",
        "text/plain",
        "proxy-connection:",
        "proxy-authorization:",
        "upgrade:",
        "h2c",
        "stale-sess",
        "spoof-prof",
        "spoof-cid",
        "spoof-tkt",
        "sec-fetch-site:",
    ] {
        assert!(!seen.contains(forbidden), "leaked {forbidden} in {seen}");
    }
}
