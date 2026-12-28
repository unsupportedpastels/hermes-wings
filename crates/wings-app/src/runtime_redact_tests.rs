use super::sanitize_error_message;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

#[test]
fn sanitize_error_message_url_brackets_and_json_apostrophes() {
    crate::install_test_guards();
    let f = |s| sanitize_error_message(s, &[]);

    // C-R: no stray `]` on redacted query params or bracket-wrapped URLs (including `[REDACTED]`).
    for (raw, want) in [
        ("https://example.test/ws?code=0", "https://example.test/ws"),
        (
            "[https://example.test/ws?code=0]",
            "[https://example.test/ws]",
        ),
        (
            "(https://example.test/ws?code=0).",
            "(https://example.test/ws).",
        ),
        (
            "https://example.test/ws?code=[REDACTED]",
            "https://example.test/ws",
        ),
        (
            "[https://example.test/ws?code=[REDACTED]]",
            "[https://example.test/ws]",
        ),
        (
            "https://u:[REDACTED]@example.test/ws?code=0",
            "https://example.test/ws",
        ),
        (
            r#"{"url":"https://example.test/ws?code=0"}"#,
            r#"{"url":"https://example.test/ws"}"#,
        ),
        (
            "https://example.test/ws?code=0]",
            "https://example.test/ws]",
        ),
        ("nothttp://u:pw@host", "nothttp://u:[redacted]@host"),
    ] {
        assert_eq!(f(raw), want, "{raw}");
    }
    assert_eq!(
        sanitize_error_message("https://example.test/ws/secret123", &["secret123"]),
        "https://example.test/ws/[redacted]"
    );

    // C-J: unclosed apostrophe inside a JSON string field never consumes sibling JSON fields.
    for raw in [
        r#"{"message":"passphrase='first","ok":true,"items":["can't"]}"#,
        r#"{"message":"token='first","ok":true,"items":["can't"]}"#,
        r#"{"message":"token='first second","ok":true, "items":["can't"]}"#,
        r#"{"message":"token='first\"","ok":true,"items":["can't"]}"#,
        r#"{"message":"code_verifier='first second","ok":true,"items":["can't"]}"#,
        r#"{"message":"authorization: Bearer 'first","ok":true,"items":["can't"]}"#,
        r#"{"message":"token: 'first","ok":true,"items":["can't"]}"#,
        r#"{"password":"s \"1\"","message":"token='first","ok":true,"items":["can't"]}"#,
    ] {
        let out = f(raw);
        let v: Value = serde_json::from_str(&out)
            .unwrap_or_else(|e| panic!("invalid json for {raw}: {e}: {out}"));
        assert_eq!(v["ok"], json!(true), "{raw} -> {out}");
        assert_eq!(v["items"], json!(["can't"]), "{raw} -> {out}");
        assert!(
            !v["message"].as_str().unwrap().contains("first"),
            "{raw} -> {out}"
        );
    }

    // Closed single-quoted value across whitespace inside a JSON string still redacts both tokens.
    let closed: Value = serde_json::from_str(&f(
        r#"{"message":"code_verifier='a b'","ok":true,"items":["can't"]}"#,
    ))
    .unwrap();
    assert_eq!(closed["ok"], json!(true));
    assert_eq!(closed["items"], json!(["can't"]));
    assert!(!closed["message"].as_str().unwrap().contains("'a"));

    // Non-JSON single-quoted values containing `"` stay redacted.
    assert_eq!(
        f(r#"password='a"b' token='c d' ok"#),
        "password='[redacted]' token='[redacted]' ok"
    );

    let adv = r#"{"m":"token='first"},"#.repeat(10_000);
    let t0 = Instant::now();
    let _ = f(&adv);
    assert!(t0.elapsed() < Duration::from_secs(2));
}
