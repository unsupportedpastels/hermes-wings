use super::{probe_remote_auth, test_remote_connection, validate_probe_url};
use std::io::ErrorKind;
use std::net::TcpListener;

const INVALID_URL_ERR: &str = "Enter a valid http(s) gateway URL.";

#[test]
fn validate_probe_url_rejects_percent_and_dot_segments() {
    for (raw, want) in [
        (
            "http://localhost:8642/v1.2/gw/",
            "http://localhost:8642/v1.2/gw",
        ),
        (
            "https://gateway.example.test/v1.2/gw/",
            "https://gateway.example.test/v1.2/gw",
        ),
    ] {
        assert_eq!(validate_probe_url(raw).as_deref(), Ok(want));
    }

    let Ok(listener) = TcpListener::bind("127.0.0.1:0") else {
        panic!("bind failed");
    };
    assert!(listener.set_nonblocking(true).is_ok());
    let Ok(addr) = listener.local_addr() else {
        panic!("local_addr failed");
    };

    for suffix in [
        "/.",
        "/..",
        "/a/..",
        "/a/../b",
        "/./hermes",
        "/a/./b",
        "/%2fadmin",
        "/%2e%2e/admin",
        "/%252e",
        "/%00",
    ] {
        let raw = format!("http://{addr}{suffix}");
        assert_eq!(
            validate_probe_url(&raw),
            Err(INVALID_URL_ERR.to_owned()),
            "{raw:?}"
        );
        let probe = probe_remote_auth(&raw, &[]);
        assert!(!probe.reachable, "probe accepted {raw:?}");
        assert_eq!(probe.error.as_deref(), Some(INVALID_URL_ERR));
        assert_eq!(
            test_remote_connection(&raw, false, "t", &[]),
            Err(INVALID_URL_ERR.to_owned())
        );
    }

    for bad in [
        "https://gateway.example.test/.",
        "https://gateway.example.test/a/..",
        "https://gateway.example.test/%2f",
        "http://localhost:8642/a/..",
        "HTTP://127.0.0.1:8642/a/..",
        "http://[::1]:8642/%2e",
        "http://[::1%25lo]:8642",
    ] {
        assert_eq!(
            validate_probe_url(bad),
            Err(INVALID_URL_ERR.to_owned()),
            "{bad:?}"
        );
    }

    assert!(matches!(
        listener.accept(),
        Err(err) if err.kind() == ErrorKind::WouldBlock
    ));
}
