use super::redact_scan::url_param_scan_steps;
use crate::core::Client;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

#[test]
fn encoded_query_scan_is_linear_on_repeated_params_and_stops_at_delimiters() {
    let mut prev_steps = 0usize;
    for n in [128, 256, 512, 1024, 2048] {
        let s = "%26x%3D1".repeat(n);
        let (matched, steps) = url_param_scan_steps(&s);
        assert!(!matched, "unexpected match for n={n}");
        assert!(!Client::has_credential_shape(&s));
        assert!(steps <= s.len(), "n={n}: steps={steps} len={}", s.len());
        if prev_steps > 0 {
            assert_eq!(steps, prev_steps * 2, "n={n} should scale strictly 2x");
        }
        prev_steps = steps;
    }

    let masked = "%26token%3D%2A%2A%2A".repeat(2048);
    let (matched, steps) = url_param_scan_steps(&masked);
    assert!(!matched);
    assert!(steps <= masked.len(), "masked steps={steps}");

    let big = "%26x%3D1".repeat(32_768);
    let t0 = Instant::now();
    assert!(!Client::has_credential_shape(&big));
    assert!(t0.elapsed() < Duration::from_secs(2));

    assert_eq!(
        Client::redact_credential_shapes("https://example.test/cb%3Ftoken%3Dxyz987%26ok%3D1"),
        "https://example.test/cb%3Ftoken%3D[redacted]%26ok%3D1"
    );
    assert_eq!(
        Client::redact_credential_shapes("https://example.test/cb%3Ftoken%3Dxyz987&ok=1"),
        "https://example.test/cb%3Ftoken%3D[redacted]&ok=1"
    );
    assert_eq!(
        Client::redact_credential_shapes("https://example.test/cb%253Ftoken%253Dxyz%2526ok%253D1"),
        "https://example.test/cb%253Ftoken%253D[redacted]%2526ok%253D1"
    );
    assert_eq!(
        Client::redact_credential_shapes(
            "https://example.test/cb?next=https%3A%2F%2Fx%2F%3Ftoken%3Dsec%26a%3D1&page=2"
        ),
        "https://example.test/cb?next=https%3A%2F%2Fx%2F%3Ftoken%3D[redacted]%26a%3D1&page=2"
    );
    assert!(!Client::has_credential_shape(
        "https://example.test/cb%3Ftoken%3D%2A%2A%2A"
    ));
    assert!(!Client::has_credential_shape(
        "https://example.test/cb%253Ftoken%253D%252A%252A%252A"
    ));
}

#[test]
fn single_quote_in_json_string_stays_bounded_to_enclosing_field() {
    let raw = r#"{"message":"passphrase='first","ok":true,"items":["can't"]}"#;
    let out = Client::redact_credential_shapes(raw);
    let parsed: Value =
        serde_json::from_str(&out).unwrap_or_else(|e| panic!("invalid json: {e}: {out}"));
    assert_eq!(parsed["message"], "passphrase='[redacted]");
    assert_eq!(parsed["ok"], json!(true));
    assert_eq!(parsed["items"], json!(["can't"]));
    assert_eq!(Client::redact_credential_shapes(&out), out);

    // Unclosed apostrophe in one JSON field must not suppress closed single-quoted values later.
    let two = r#"{"a":"passphrase='first","b":"token='two words'","items":["can't"]}"#;
    let out2: Value = serde_json::from_str(&Client::redact_credential_shapes(two)).unwrap();
    assert_eq!(out2["a"], "passphrase='[redacted]");
    assert_eq!(out2["b"], "token='[redacted]'");
    assert_eq!(out2["items"], json!(["can't"]));

    // Unclosed apostrophe in Bearer / Digest headers inside JSON stays bounded.
    let bearer = r#"{"message":"Authorization: Bearer 'first","ok":true,"items":["can't"]}"#;
    let ob: Value = serde_json::from_str(&Client::redact_credential_shapes(bearer)).unwrap();
    assert_eq!(ob["message"], "Authorization: Bearer '[redacted]");
    assert_eq!(ob["ok"], json!(true));
    assert_eq!(ob["items"], json!(["can't"]));

    let digest = r#"{"message":"Authorization: Digest u='a', r='b","ok":true,"items":["can't"]}"#;
    let od: Value = serde_json::from_str(&Client::redact_credential_shapes(digest)).unwrap();
    assert_eq!(od["ok"], json!(true));
    assert_eq!(od["items"], json!(["can't"]));
    assert!(!od["message"].as_str().unwrap().contains("'a'"));
    assert!(!od["message"].as_str().unwrap().contains("'b"));

    let digest_eq = r#"{"message":"Authorization: Digest r=","ok":true}"#;
    let ode: Value = serde_json::from_str(&Client::redact_credential_shapes(digest_eq)).unwrap();
    assert_eq!(ode["ok"], json!(true));

    // Preceding quoted password value and escaped quotes/backslashes keep quote state aligned.
    let mixed =
        r#"{"password":"s \"1\"","message":"passphrase='first\\","ok":true,"items":["can't"]}"#;
    let om: Value = serde_json::from_str(&Client::redact_credential_shapes(mixed)).unwrap();
    assert_eq!(om["password"], "[redacted]");
    assert_eq!(om["ok"], json!(true));
    assert_eq!(om["items"], json!(["can't"]));

    let esc_q = r#"{"message":"passphrase='first\"","ok":true,"items":["can't"]}"#;
    let oe: Value = serde_json::from_str(&Client::redact_credential_shapes(esc_q)).unwrap();
    assert_eq!(oe["ok"], json!(true));
    assert_eq!(oe["items"], json!(["can't"]));

    // Non-JSON single-quoted values containing a double quote remain fully redacted.
    assert_eq!(
        Client::redact_credential_shapes(r#"password='a"b' token='c d' ok"#),
        "password='[redacted]' token='[redacted]' ok"
    );

    // Many repeated unclosed apostrophes inside JSON strings stay linear.
    let adv = r#"{"m":"passphrase='first"},"#.repeat(10_000);
    let t0 = Instant::now();
    let _ = Client::redact_credential_shapes(&adv);
    assert!(t0.elapsed() < Duration::from_secs(2));
}
