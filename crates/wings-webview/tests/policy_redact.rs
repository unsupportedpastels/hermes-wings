//! Trace URL redaction fuzz and regression cases.

use wings_webview::policy::*;

/// Round 8 (decision 2): 55,000-input fuzz over `redact_trace_url_with` and
/// `redact_trace_suffix` verifying 0 leaks (no 4+ character substring of any
/// injected non-allowlisted part appears in output) and strict output grammar.
#[test]
fn redact_trace_url_fuzz_50000_zero_leaks() {
    let mut seed: u64 = 0x5E_ED_8A_CC_20_26_12_17;
    let next = |s: &mut u64| -> u64 {
        let mut x = *s;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *s = x;
        x
    };
    let rand_marker = |s: &mut u64, prefix: &str, len: usize| -> String {
        const ALPHA: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
        let mut out = String::from(prefix);
        for _ in 0..len {
            out.push(ALPHA[(next(s) as usize) % ALPHA.len()] as char);
        }
        out
    };
    let rand_hex = |s: &mut u64, len: usize| -> String {
        const HEX: &[u8] = b"0123456789abcdef";
        let mut out = String::with_capacity(len);
        for _ in 0..len {
            out.push(HEX[(next(s) as usize) % HEX.len()] as char);
        }
        out
    };
    let has_4char_leak = |out: &str, secret: &str| -> Option<String> {
        let chars: Vec<char> = secret.chars().collect();
        if chars.len() < 4 {
            return None;
        }
        for w in chars.windows(4) {
            let sub: String = w.iter().collect();
            if out.contains(&sub) {
                return Some(sub);
            }
        }
        None
    };
    let allowed_out = |out: &str| -> bool {
        if out.is_empty() || out == "about:blank" || out == "<scheme>:<redacted>" {
            return true;
        }
        if let Some(n) = out
            .strip_prefix("<opaque:")
            .and_then(|s| s.strip_suffix('>'))
        {
            return !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
        }
        if matches!(
            out,
            "data:<redacted>"
                | "blob:<redacted>"
                | "about:<redacted>"
                | "mailto:<redacted>"
                | "javascript:<redacted>"
        ) {
            return true;
        }
        if let Some(rest) = out.strip_prefix("hermes-preview://T") {
            let digits_end = rest
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(rest.len());
            if digits_end == 0 {
                return false;
            }
            let tail = &rest[digits_end..];
            return tail.is_empty() || tail.starts_with("/<path:") || tail.starts_with("<path:");
        }
        if let Some(rest) = out.strip_prefix("file://") {
            return rest.starts_with("/<path:") || rest.starts_with("<path:");
        }
        if let Some(rest) = out
            .strip_prefix("http://")
            .or_else(|| out.strip_prefix("https://"))
        {
            let auth_end = rest
                .find("/<path:")
                .or_else(|| rest.find("<path:"))
                .unwrap_or(rest.len());
            let auth = &rest[..auth_end];
            if auth.is_empty() || auth.contains(['@', ';', ' ', '\t', '\r', '\n']) {
                return false;
            }
            // No non-redacted 8+ hex labels allowed in host.
            let host_only = if let Some(h) = auth.strip_prefix('[') {
                h.split_once(']').map(|(a, _)| a).unwrap_or("")
            } else {
                auth.split_once(':').map(|(a, _)| a).unwrap_or(auth)
            };
            if host_only != "::1" && host_only.parse::<std::net::Ipv4Addr>().is_err() {
                for label in host_only.split('.') {
                    if label != "<redacted>"
                        && label.len() >= 8
                        && label.bytes().all(|b| b.is_ascii_hexdigit())
                    {
                        return false;
                    }
                }
            }
            return true;
        }
        false
    };

    let controls = ["\x00", "\n", "\r", "\t", "\x0b", "\x1f", "\x7f", " "];
    let mut leaks = 0usize;
    let mut grammar_failures = 0usize;
    let total = 55_000usize;
    for i in 0..total {
        let m_user = rand_marker(&mut seed, "Zq", 10);
        let m_pass = rand_marker(&mut seed, "Kw", 10);
        let m_path = rand_marker(&mut seed, "Vx", 12);
        let m_query = rand_marker(&mut seed, "Qy", 10);
        let m_frag = rand_marker(&mut seed, "Fg", 10);
        let hex_len = 8 + ((next(&mut seed) as usize) % 33);
        let m_hex = rand_hex(&mut seed, hex_len);
        let m_tok = rand_hex(&mut seed, 32);
        let m_sec = rand_hex(&mut seed, 32);
        let ctl = controls[(next(&mut seed) as usize) % controls.len()];

        let mut secrets = vec![
            m_user.as_str(),
            m_pass.as_str(),
            m_path.as_str(),
            m_query.as_str(),
            m_frag.as_str(),
            m_hex.as_str(),
            m_tok.as_str(),
            m_sec.as_str(),
        ];

        let input = match i % 22 {
            0 => format!("/Users/{m_user}/{m_path}/file.txt:123"),
            1 => format!("/Users/{m_user}/{m_path}://foo/{m_query}"),
            2 => format!("/tmp/{m_hex}:x"),
            3 => format!("foo/Users/{m_user}/{m_path}://{m_frag}"),
            4 => format!("{m_user}_{m_sec}:{m_path}"),
            5 => format!("http://{m_user}:{m_pass}"),
            6 => format!("http://{m_user}:{m_pass}/{m_path}?k={m_query}#{m_frag}"),
            7 => format!("https://{m_user}:{m_pass}@example.com/{m_path}?k={m_query}#{m_frag}"),
            8 => format!("https://{m_hex}.example.com/{m_path}?k={m_query}"),
            9 => format!("https://{m_hex}.{m_path}.example.com:8443/{m_query}"),
            10 => format!("http://example.com{ctl}/{m_path}"),
            11 => format!("http://example.com;{m_path}?{m_query}"),
            12 => format!("hermes-preview://{m_tok}/{m_sec}/{m_path}?q={m_query}#{m_frag}"),
            13 => format!("hermes-preview://{m_tok}//{m_sec}\\{m_path}#{m_frag}"),
            14 => format!("file:///{m_user}/{m_path}:99/{m_query}?k={m_frag}"),
            15 => format!("data:text/html,{m_path}{m_query}"),
            16 => format!("mailto:{m_user}@{m_path}.invalid"),
            17 => format!("javascript:{m_path}('{m_query}')"),
            18 => format!("custom{m_hex}://{m_user}:{m_pass}@{m_path}/{m_query}"),
            19 => format!("héllo{m_path}://{m_user}/{m_query}"),
            20 => {
                // Very long 4 KiB token.
                let long = m_tok.repeat(128);
                format!("hermes-preview://{long}/{m_sec}/{m_path}")
            }
            _ => format!("http://[{m_path}]:8080/{m_query}"),
        };
        let got = redact_trace_url_with(&input, |_| "T1".into());
        if !allowed_out(&got) {
            grammar_failures += 1;
        }
        // Only check secrets that don't overlap fixed literal template words.
        secrets.retain(|s| !s.is_empty());
        for sec in &secrets {
            if let Some(sub) = has_4char_leak(&got, sec) {
                // Exclude false positives from exact template characters (like "exam" — never in our Zq/Kw/Vx/Qy/Fg prefixes; hex could overlap "dead"/"fade"/"cafe"/"beef"/"feed"/"a1b2" etc. which aren't in templates anyway except "file"/"data"/"blob"/"dead"/"feed"/"cafe" — check only non-template substrings).
                const TEMPLATE: &str = "hermes-preview://T1/<path:,empty?q#f>file://http://https://<redacted><scheme>:<opaque:0123456789>data:blob:about:blankmailto:javascript:example.com:8443:8080";
                if !TEMPLATE.contains(&sub) {
                    leaks += 1;
                    break;
                }
            }
        }
        // Also fuzz redact_trace_suffix.
        let suf = match i % 5 {
            0 => format!("?k={m_query}"),
            1 => format!("#{m_frag}"),
            2 => format!("?k={m_query}#{m_frag}"),
            3 => format!("/{m_path}?k={m_query}"),
            _ => format!("?k={m_query}{ctl}{m_frag}"),
        };
        let sgot = redact_trace_suffix(&suf);
        let svalid = matches!(sgot.as_str(), "" | "?q" | "#f" | "?q#f")
            || sgot
                .strip_prefix("<opaque:")
                .and_then(|x| x.strip_suffix('>'))
                .is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()));
        if !svalid {
            grammar_failures += 1;
        }
        for sec in [&m_path, &m_query, &m_frag] {
            if let Some(sub) = has_4char_leak(&sgot, sec) {
                const STEMP: &str = "?q#f<opaque:0123456789>";
                if !STEMP.contains(&sub) {
                    leaks += 1;
                }
            }
        }
    }
    assert_eq!(
        (leaks, grammar_failures),
        (0, 0),
        "55,000-input redaction fuzz found leaks/grammar errors"
    );
}

/// Round 8 (decision 2): `redact_trace_url_with` prints only an allowlisted
/// shape and `<opaque:N>` for any malformed input.
#[test]
fn redact_trace_url_hides_all_secrets_paths_queries_and_fragments() {
    let tok = "deadbeefcafebabe0123456789abcdef";
    let sec = "0123456789abcdef0123456789abcdef";
    let table = std::cell::RefCell::new(Vec::<String>::new());
    let redact = |u: &str| {
        redact_trace_url_with(u, |auth| {
            let mut v = table.borrow_mut();
            let i = match v.iter().position(|x| x == auth) {
                Some(i) => i + 1,
                None => {
                    v.push(auth.to_string());
                    v.len()
                }
            };
            format!("T{i}")
        })
    };
    let cases = [
        (
            format!("hermes-preview://{tok}/{sec}"),
            "hermes-preview://T1/<path:1>",
        ),
        (
            format!("hermes-preview://{tok}/{sec}?k=secretval"),
            "hermes-preview://T1/<path:1?q>",
        ),
        (
            format!("hermes-preview://{tok}/{sec}#topsecret"),
            "hermes-preview://T1/<path:1#f>",
        ),
        (
            format!("hermes-preview://{tok}//{sec}/a.html"),
            "hermes-preview://T1/<path:2,empty>",
        ),
        (
            format!("hermes-preview://{tok}\\{sec}\\a.html"),
            "hermes-preview://T1<path:2>",
        ),
        (
            format!(
                "hermes-preview://{tok}/{sec}/Users/acct/.cache/hermes-wings-cache/run-a/out/sample/pages/site/index.html"
            ),
            "hermes-preview://T1/<path:11>",
        ),
        (
            format!(
                "hermes-preview://{tok}/{sec}/Users/acct/site/page.html?q=1&r=%2F..%2F.env#fragsecret"
            ),
            "hermes-preview://T1/<path:5?q#f>",
        ),
        (
            format!("hermes-preview://{tok}?k=secretval"),
            "hermes-preview://T1<path:0?q>",
        ),
        (
            format!("hermes-preview://{tok}#topsecret"),
            "hermes-preview://T1<path:0#f>",
        ),
        (
            "hermes-preview://other-token/x".to_string(),
            "hermes-preview://T2/<path:1>",
        ),
        (
            "file:///Users/acct/.ssh/id_rsa".to_string(),
            "file:///<path:4>",
        ),
        (
            "file:///Users/acct/secret.txt?a=secretval#fragsecret".to_string(),
            "file:///<path:3?q#f>",
        ),
        (
            "https://user:pass@example.com/private/path?token=abc#sec".to_string(),
            "https://example.com/<path:2?q#f>",
        ),
        (
            "http://127.0.0.1:5173/api/key?k=secretval#fragsecret".to_string(),
            "http://127.0.0.1:5173/<path:2?q#f>",
        ),
        (
            "data:text/html,%3Ch1%3Esecretval%3C/h1%3E".to_string(),
            "data:<redacted>",
        ),
        ("mailto:person@example.com".to_string(), "mailto:<redacted>"),
        (
            "javascript:alert('secretval')".to_string(),
            "javascript:<redacted>",
        ),
        ("about:blank".to_string(), "about:blank"),
        ("".to_string(), ""),
        // Round 8: raw paths with ':' / '://', non-RFC-3986 prefixes, non-allowlisted schemes.
        (
            "/Users/acct/secret_dir/file.txt:123".to_string(),
            "<opaque:35>",
        ),
        (
            "/Users/acct/secret_dir://foo/bar".to_string(),
            "<opaque:32>",
        ),
        (format!("/tmp/{tok}:x"), "<opaque:39>"),
        ("foo/Users/acct/secret://bar".to_string(), "<opaque:27>"),
        (format!("secret_{sec}:foo"), "<opaque:43>"),
        (format!("secret{sec}:foo"), "<scheme>:<redacted>"),
        (
            "ftp://user:pass@example.com/secretval".to_string(),
            "<scheme>:<redacted>",
        ),
        (
            "example-app://open/secretval".to_string(),
            "<scheme>:<redacted>",
        ),
        // Round 8: user:pass without '@', whitespace/control/semicolon delimiters.
        ("http://myuser:mypassword".to_string(), "<opaque:24>"),
        (
            "http://myuser:mypassword/private".to_string(),
            "<opaque:32>",
        ),
        ("http://example.com\n/secretval".to_string(), "<opaque:29>"),
        ("http://example.com\r/secretval".to_string(), "<opaque:29>"),
        ("http://example.com\t/secretval".to_string(), "<opaque:29>"),
        ("http://example.com /secretval".to_string(), "<opaque:29>"),
        (
            "http://example.com;secretval".to_string(),
            "http://example.com<path:1>",
        ),
        (
            "http://myuser:mypassword;secretval".to_string(),
            "<opaque:34>",
        ),
        ("http://example.com:".to_string(), "<opaque:19>"),
        ("http://:8080/x".to_string(), "<opaque:14>"),
        ("http://example.com:99999/x".to_string(), "<opaque:26>"),
        // Round 8: 8+ hex / base64-like subdomain labels replaced.
        (
            format!("https://{tok}.example.com/a"),
            "https://<redacted>.example.com/<path:1>",
        ),
        (
            "https://a1b2c3d4.example.com:8443/x".to_string(),
            "https://<redacted>.example.com:8443/<path:1>",
        ),
        (
            "https://deadbeef.example.com/x".to_string(),
            "https://<redacted>.example.com/<path:1>",
        ),
        (
            "https://AbCdEfGhIj.example.com/x".to_string(),
            "https://<redacted>.example.com/<path:1>",
        ),
        // Round 8: IPv6 literal valid vs invalid.
        (
            "http://[::1]:8080/api".to_string(),
            "http://[::1]:8080/<path:1>",
        ),
        (
            "http://[not-ipv6-secret]:8080/api".to_string(),
            "<opaque:33>",
        ),
        // Round 8: missing '//' for hierarchical allowlisted schemes.
        ("file:/Users/acct/secret.txt".to_string(), "<opaque:27>"),
        ("http:secretval".to_string(), "<opaque:14>"),
        ("  /Users/acct/secret:123".to_string(), "<opaque:24>"),
        ("héllo://secretval".to_string(), "<opaque:18>"),
        // Round 9 (kills N07_redact_scheme_allows_non_alpha_first, N08_redact_preview_drops_whitespace_check).
        ("1http://example.com/a".to_string(), "<opaque:21>"),
        ("+foo:bar".to_string(), "<opaque:8>"),
        ("hermes-preview://tok foo/bar".to_string(), "<opaque:28>"),
    ];
    let forbidden = [
        tok,
        sec,
        "Users",
        "acct",
        ".ssh",
        "id_rsa",
        "secretval",
        "topsecret",
        "fragsecret",
        "a.html",
        "index.html",
        "page.html",
        "user",
        "pass",
        "private",
        "token=abc",
        "person@example.com",
        "alert",
        "myuser",
        "mypassword",
        "secret_dir",
        "a1b2c3d4",
        "AbCdEfGhIj",
        "not-ipv6",
        "héllo",
    ];
    for (input, expected) in cases {
        let got = redact(&input);
        assert_eq!(got, expected, "input={input:?}");
        for bad in forbidden {
            assert!(
                !got.contains(bad),
                "leaked {bad:?} in {got:?} for {input:?}"
            );
        }
    }
    assert_eq!(redact_trace_suffix(""), "");
    assert_eq!(redact_trace_suffix("?k=secretval"), "?q");
    assert_eq!(redact_trace_suffix("#topsecret"), "#f");
    assert_eq!(redact_trace_suffix("?k=secretval#topsecret"), "?q#f");
    assert_eq!(redact_trace_suffix("/unexpected/path"), "<opaque:16>");
    assert_eq!(redact_trace_suffix("/Users/acct/secret?a=1"), "<opaque:22>");
    assert_eq!(redact_trace_suffix("?k=bad\nline"), "<opaque:11>");
    assert_eq!(redact_trace_suffix("#frag\0nul"), "<opaque:9>");
}
