use std::path::Path;

use super::{
    build_csp_header, content_type_for_path, is_api_proxy_path, is_safe_api_target,
    parse_request_head,
};

#[test]
fn content_types_cover_webapp_extensions() {
    for (name, expected) in [
        ("index.html", "text/html; charset=utf-8"),
        ("page.htm", "text/html; charset=utf-8"),
        ("app.js", "text/javascript; charset=utf-8"),
        ("mod.mjs", "text/javascript; charset=utf-8"),
        ("style.css", "text/css; charset=utf-8"),
        ("data.json", "application/json; charset=utf-8"),
        ("app.js.map", "application/json; charset=utf-8"),
        ("icon.svg", "image/svg+xml"),
        ("logo.png", "image/png"),
        ("photo.jpg", "image/jpeg"),
        ("photo.JPEG", "image/jpeg"),
        ("hero.webp", "image/webp"),
        ("art.avif", "image/avif"),
        ("ART.AVIF", "image/avif"),
        ("anim.gif", "image/gif"),
        ("favicon.ico", "image/x-icon"),
        ("font.woff2", "font/woff2"),
        ("font.woff", "font/woff"),
        ("font.ttf", "font/ttf"),
        ("engine.wasm", "application/wasm"),
        ("LICENSE.txt", "text/plain; charset=utf-8"),
        ("blob.bin", "application/octet-stream"),
        (".hermes-product", "application/octet-stream"),
    ] {
        assert_eq!(content_type_for_path(Path::new(name)), expected, "{name}");
    }
}

#[test]
fn csp_header_is_strict_and_permits_required_webapp_sources() {
    let csp = build_csp_header(41_937, Some("abc123=="));
    assert!(!csp.contains("'unsafe-eval'"));
    assert!(!csp.contains('*'));
    let directives: Vec<&str> = csp
        .split(';')
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .collect();
    let expected = [
        "default-src 'none'",
        "script-src 'self' blob: 'wasm-unsafe-eval' 'sha256-abc123=='",
        "script-src-attr 'none'",
        "style-src 'self' 'unsafe-inline'",
        "font-src 'self' data:",
        "connect-src 'self' ws://127.0.0.1:41937 data: blob: https://nousresearch.github.io https://hermes-agent.nousresearch.com",
        "img-src 'self' data: blob: https: http:",
        "media-src 'self' data: blob: https: http:",
        "worker-src 'self' blob:",
        "frame-src 'self' blob: data:",
        "object-src 'none'",
        "base-uri 'none'",
        "form-action 'none'",
        "frame-ancestors 'none'",
    ];
    assert_eq!(directives, expected, "unexpected CSP directives: {csp}");
    for bad in [
        "",
        "abc' 'unsafe-inline",
        "abc; default-src *",
        "abc\r\nX-Injected: 1",
        "abc def",
        "abc\0",
    ] {
        assert!(
            !build_csp_header(41_937, Some(bad)).contains("'sha256-"),
            "bad hash must be omitted: {bad:?}"
        );
    }
    assert!(!build_csp_header(41_937, None).contains("'sha256-"));
}

#[test]
fn csp_connect_src_allows_only_exact_catalog_origins() {
    let csp = build_csp_header(41_937, Some("abc123=="));
    let find = |name: &str| {
        let matches: Vec<&str> = csp
            .split(';')
            .map(str::trim)
            .filter_map(|d| d.strip_prefix(&format!("{name} ")))
            .collect();
        assert_eq!(matches.len(), 1, "expected exactly one {name} in {csp}");
        matches[0]
            .split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };

    let connect = find("connect-src");
    assert_eq!(
        connect,
        vec![
            "'self'",
            "ws://127.0.0.1:41937",
            "data:",
            "blob:",
            "https://nousresearch.github.io",
            "https://hermes-agent.nousresearch.com",
        ]
    );
    for forbidden in [
        "*",
        "https:",
        "http:",
        "ws:",
        "wss:",
        "https://evil.example",
        "https://github.com",
        "https://*.nousresearch.com",
        "https://*.github.io",
        "https://nousresearch.com",
        "http://nousresearch.github.io",
        "http://hermes-agent.nousresearch.com",
    ] {
        assert!(
            !connect.iter().any(|t| t == forbidden),
            "forbidden {forbidden} in connect-src: {connect:?}"
        );
    }

    let script = find("script-src");
    for forbidden in [
        "*",
        "https:",
        "http:",
        "https://nousresearch.github.io",
        "https://hermes-agent.nousresearch.com",
        "https://evil.example",
    ] {
        assert!(
            !script.iter().any(|t| t == forbidden),
            "forbidden {forbidden} in script-src: {script:?}"
        );
    }
}

#[test]
fn request_head_and_api_path_reject_controls_non_tokens_and_encoded_ws() {
    for bad in [
        "GET / HTTP/1.1\r\nX(Bad): 1\r\n\r\n".as_bytes(),
        "GET / HTTP/1.1\r\nX-B\x0bd: 1\r\n\r\n".as_bytes(),
        "GET / HTTP/1.1\r\nX-Bad: a\x0bb\r\n\r\n".as_bytes(),
        "GET / HTTP/1.1\r\nX-Bad: a\x7fb\r\n\r\n".as_bytes(),
        "GET / HTTP/1.1\r\nX-Bare: a\nb\r\n\r\n".as_bytes(),
        "GET\t / HTTP/1.1\r\nHost: 127.0.0.1:1\r\n\r\n".as_bytes(),
        "GET /a\tb HTTP/1.1\r\nHost: 127.0.0.1:1\r\n\r\n".as_bytes(),
        "G(E)T / HTTP/1.1\r\nHost: 127.0.0.1:1\r\n\r\n".as_bytes(),
    ] {
        assert!(parse_request_head(bad).is_none(), "expected None: {bad:?}");
    }
    // Non-ASCII NBSP is NOT HTTP OWS and must not be stripped from header values.
    let nbsp = "GET / HTTP/1.1\r\nContent-Length: \u{00a0}0\r\n\r\n";
    let parsed = parse_request_head(nbsp.as_bytes()).expect("utf8 head");
    assert_eq!(
        parsed.headers[0],
        ("content-length".into(), "\u{00a0}0".into())
    );

    for blocked_ws in [
        "/api/ws",
        "/api/ws/sub",
        "/api/%77s",
        "/api/%57%53",
        "/api//ws",
        "/api/./ws",
        "/api/ws%2fsub",
    ] {
        assert!(!is_api_proxy_path(blocked_ws), "{blocked_ws}");
    }
    assert!(is_api_proxy_path("/api/ws-ticket"));
    assert!(is_api_proxy_path("/api/sessions"));

    assert!(!is_safe_api_target("/api/foo\tbar", None));
    assert!(!is_safe_api_target("/api/foo%09bar", None));
    assert!(!is_safe_api_target("/api/foo", Some("a=1\x0bb=2")));
    assert!(!is_safe_api_target("/api/foo", Some("a=1#frag")));
    assert!(is_safe_api_target("/api/foo%20bar", Some("q=a%0ab")));
}
