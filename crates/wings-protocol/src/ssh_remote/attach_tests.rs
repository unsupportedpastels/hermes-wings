use super::*;

#[test]
fn only_a_plain_loopback_endpoint_is_forwarded() {
    let at = |origin: &str| {
        endpoint(
            &json!({ "api_origin": origin, "runtime_protocol": 1, "instance_id": "i",
            "profile_id": "/h", "capabilities": ["session-authority-v1"] }),
        )
    };
    assert_eq!(
        at("http://127.0.0.1:8642").unwrap().remote,
        "127.0.0.1:8642"
    );
    assert_eq!(at("http://[::1]:8642/").unwrap().remote, "[::1]:8642");
    for bad in [
        "http://192.0.2.5:8642",
        "https://127.0.0.1:8642",
        "http://127.0.0.1",
        "http://127.0.0.1:8642/x",
        "http://a:b@127.0.0.1:8642",
        "http://127.0.0.1:8642/?t=1",
        "http://127.0.0.1.example.test:8642",
        "nonsense",
    ] {
        assert_eq!(at(bad), None, "{bad}");
    }
    let old = json!({ "api_origin": "http://127.0.0.1:1", "runtime_protocol": 2,
        "instance_id": "i", "profile_id": "/h", "capabilities": ["session-authority-v1"] });
    assert_eq!(endpoint(&old), None);
}

#[test]
fn profile_names_never_carry_options_or_shell_text() {
    assert_eq!(profile_arg("  ").unwrap(), "default");
    assert_eq!(profile_arg(" Work_2 ").unwrap(), "work_2");
    for bad in ["-x", "a b", "a;id", "$(id)", "a/b", "..", "a\nb"] {
        assert_eq!(profile_arg(bad).unwrap_err().kind, "bad-profile", "{bad}");
    }
}

#[test]
fn ticket_replies_are_checked() {
    let ok = json!({ "ok": true, "ticket": "abc-1.2_3" });
    assert_eq!(answer(&ok).unwrap(), "abc-1.2_3");
    let odd = json!({ "ok": true, "ticket": "a\r\nx: y" });
    assert_eq!(answer(&odd).unwrap_err().kind, "gateway-ticket-refused");
    let no = json!({ "ok": false, "error": { "code": "unknown_profile", "message": "no" } });
    let no = answer(&no).unwrap_err();
    assert_eq!((no.kind, &*no.detail), ("gateway-profile-refused", "no"));
}
