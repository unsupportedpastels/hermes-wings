use super::{MAX_STREAM_TEXT_BYTES, cap_delta_with, scrub_list};
use crate::api::Connection;
use crate::core::{Chat, Client, agents};
use crate::credentials::{
    NativeTokenSet, StoredRecord, clear_runtime_record, ensure_fresh_bearer, sync_runtime_record,
};
use serde_json::json;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::time::{Duration, Instant};

struct ClearOnDrop(String);

impl Drop for ClearOnDrop {
    fn drop(&mut self) {
        clear_runtime_record(&self.0);
    }
}

fn client_with(url: &str, token: &str, oauth: bool) -> Client {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut client = Client::new(tx);
    client.connection = Some(Connection {
        url: url.into(),
        token: token.into(),
        oauth,
        profile: "default".into(),
    });
    client
}

#[test]
fn redact_scrubs_rotated_oauth_refresh_and_runtime_headers() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let _guard = ClearOnDrop(base.clone());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(&mut stream);
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") {
            reader.read_line(&mut head).unwrap();
        }
        let len = head
            .lines()
            .find_map(|l| {
                l.to_ascii_lowercase()
                    .strip_prefix("content-length: ")?
                    .parse()
                    .ok()
            })
            .unwrap_or(0);
        reader.read_exact(&mut vec![0; len]).unwrap();
        let body = r#"{"access_token":"bearer-rot-9001","refresh_token":"refresh-rot-9002","expires_at":2500000000}"#;
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    });

    sync_runtime_record(
        &base,
        &StoredRecord {
            oauth: Some(NativeTokenSet {
                access_token: "bearer-old-8001".into(),
                refresh_token: "refresh-old-8002".into(),
                expires_at: 10,
                provider: "nous".into(),
                user_id: "u-redact".into(),
                ..Default::default()
            }),
            headers: vec![
                ("CF-Access-Client-Secret".into(), "hdr-secret-9003".into()),
                ("X-Short".into(), "ok".into()),
                ("X-Three".into(), "dev".into()),
                ("X-Padded".into(), "   a   ".into()),
                ("X-Empty".into(), String::new()),
            ],
            ..Default::default()
        },
    );

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let rotated = rt
        .block_on(ensure_fresh_bearer(&base, "bearer-old-8001", false))
        .unwrap();
    server.join().unwrap();
    assert_eq!(rotated.as_deref(), Some("bearer-rot-9001"));

    // Trailing slash on Connection.url must still resolve the normalized runtime record.
    let mut client = client_with(&format!("{base}/"), "bearer-old-8001", true);

    let parked_url = "https://redact-parked-7f1a.example.test";
    let _parked_guard = ClearOnDrop(parked_url.into());
    sync_runtime_record(
        parked_url,
        &StoredRecord {
            oauth: Some(NativeTokenSet {
                access_token: "parked-rot-5001".into(),
                refresh_token: "parked-ref-5002".into(),
                expires_at: 2_500_000_000,
                ..Default::default()
            }),
            headers: vec![("X-Proxy-Key".into(), "parked-hdr-5003".into())],
            ..Default::default()
        },
    );
    let parked = client_with(parked_url, "parked-old-5000", true);
    client.parked.insert(1, agents::Parked::from(parked));

    let msg = "err bearer-old-8001 bearer-rot-9001 refresh-rot-9002 hdr-secret-9003 \
               parked-rot-5001 parked-ref-5002 parked-hdr-5003 ok dev a";
    let out = client.redact(msg);
    assert_eq!(
        out,
        "err [redacted] [redacted] [redacted] [redacted] \
         [redacted] [redacted] [redacted] ok dev a"
    );
}

#[test]
fn redact_prefers_longest_skips_short_and_does_not_rescan_placeholder() {
    let mut client = client_with("", "pref-tok", false);
    let parked = client_with("", "pref-tok-longer", false);
    client.parked.insert(1, agents::Parked::from(parked));
    let sub_placeholder = client_with("", "redact", false);
    client
        .parked
        .insert(2, agents::Parked::from(sub_placeholder));
    let short_utf8 = client_with("", "éé", false);
    client.parked.insert(3, agents::Parked::from(short_utf8));

    assert_eq!(
        client.redact("pref-tok-longer pref-tok redact éé ok"),
        "[redacted] [redacted] [redacted] éé ok"
    );
    assert_eq!(client.redact("hi"), "hi");
}

#[test]
fn cap_delta_respects_utf8_boundaries_and_overflow() {
    assert_eq!(cap_delta_with(0, "hello", 10), Some("hello"));
    assert_eq!(cap_delta_with(5, "hello", 10), Some("hello"));
    assert_eq!(cap_delta_with(8, "hello", 10), Some("he"));
    assert_eq!(cap_delta_with(9, "éx", 10), None);
    assert_eq!(cap_delta_with(8, "éx", 10), Some("é"));
    assert_eq!(cap_delta_with(7, "a😀z", 10), Some("a"));
    assert_eq!(cap_delta_with(10, "x", 10), None);
    assert_eq!(cap_delta_with(15, "x", 10), None);
}

#[test]
fn chunk_caps_at_max_stream_text_bytes_on_char_boundary_without_cloning_snapshot() {
    let mut chat = Chat::default();
    let half = "a".repeat(MAX_STREAM_TEXT_BYTES / 2);
    let almost = "b".repeat(MAX_STREAM_TEXT_BYTES / 2 - 2);
    chat.receive(&json!({"type": "message.delta", "payload": {"text": half}}));
    chat.receive(&json!({"type": "message.delta", "payload": {"text": almost}}));
    assert_eq!(chat.rows[0].text.len(), MAX_STREAM_TEXT_BYTES - 2);

    // 2 bytes left: 'c' (1 B) fits, '😀' (4 B) does not.
    chat.receive(&json!({"type": "message.delta", "payload": {"text": "c😀tail"}}));
    assert_eq!(chat.rows[0].text.len(), MAX_STREAM_TEXT_BYTES - 1);
    assert!(chat.rows[0].text.ends_with("bc"));
    assert!(chat.rows[0].streaming);

    // 1 byte left: 'é' (2 B) does not fit; 'z' (1 B) fills the exact cap.
    chat.receive(&json!({"type": "message.delta", "payload": {"text": "é"}}));
    assert_eq!(chat.rows[0].text.len(), MAX_STREAM_TEXT_BYTES - 1);
    chat.receive(&json!({"type": "message.delta", "payload": {"text": "zmore"}}));
    assert_eq!(chat.rows[0].text.len(), MAX_STREAM_TEXT_BYTES);
    assert!(chat.rows[0].text.ends_with("cz"));

    let snap = Arc::clone(chat.rows[0].snapshot());
    let rev = chat.timeline_revision;
    chat.receive(&json!({"type": "message.delta", "payload": {"text": "ignored"}}));
    assert_eq!(chat.rows[0].text.len(), MAX_STREAM_TEXT_BYTES);
    assert_eq!(chat.timeline_revision, rev);
    assert!(Arc::ptr_eq(&snap, chat.rows[0].snapshot()));
}

#[test]
fn reasoning_delta_and_available_respect_cap_and_char_boundary() {
    let mut chat = Chat::default();
    let chunk = "r".repeat(MAX_STREAM_TEXT_BYTES - 1);
    chat.receive(&json!({"type": "reasoning.delta", "payload": {"text": chunk}}));
    assert_eq!(chat.rows[0].text.len(), MAX_STREAM_TEXT_BYTES - 1);

    let snap_mid = Arc::clone(chat.rows[0].snapshot());
    let rev_mid = chat.timeline_revision;
    // 1 byte left: multi-byte scalar is skipped without cloning the shared snapshot.
    chat.receive(&json!({"type": "reasoning.delta", "payload": {"text": "é"}}));
    assert_eq!(chat.rows[0].text.len(), MAX_STREAM_TEXT_BYTES - 1);
    assert_eq!(chat.timeline_revision, rev_mid);
    assert!(Arc::ptr_eq(&snap_mid, chat.rows[0].snapshot()));

    chat.receive(&json!({"type": "reasoning.delta", "payload": {"text": "xoverflow"}}));
    assert_eq!(chat.rows[0].text.len(), MAX_STREAM_TEXT_BYTES);
    assert!(chat.rows[0].text.ends_with("rx"));

    let snap_full = Arc::clone(chat.rows[0].snapshot());
    let rev_full = chat.timeline_revision;
    chat.receive(&json!({"type": "reasoning.delta", "payload": {"text": "more"}}));
    assert_eq!(chat.rows[0].text.len(), MAX_STREAM_TEXT_BYTES);
    assert_eq!(chat.timeline_revision, rev_full);
    assert!(Arc::ptr_eq(&snap_full, chat.rows[0].snapshot()));

    // `reasoning.available` replaces the block and still enforces the cap.
    let mut over = "q".repeat(MAX_STREAM_TEXT_BYTES - 2);
    over.push_str("😀end");
    chat.receive(&json!({"type": "reasoning.available", "payload": {"text": over}}));
    assert_eq!(chat.rows[0].text.len(), MAX_STREAM_TEXT_BYTES - 2);
    assert!(chat.rows[0].text.ends_with('q'));
    chat.receive(&json!({"type": "reasoning.available", "payload": {"text": "short"}}));
    assert_eq!(chat.rows[0].text, "short");
}

#[test]
fn scrub_list_is_linear_on_repeated_short_and_tail_secret() {
    let reps = 262_144; // 1 MiB of repeated 4-byte secret.
    let mut input = "abcd".repeat(reps);
    input.push_str("tail-secret-9999");
    let secrets = vec![
        "tail-secret-9999".into(),
        "abcd".into(),
        "never-present-token".into(),
    ];
    let started = Instant::now();
    let out = scrub_list(&input, secrets);
    let elapsed = started.elapsed();
    assert_eq!(out.len(), "[redacted]".len() * (reps + 1));
    assert!(!out.contains("abcd") && !out.contains("tail-secret-9999"));
    assert!(
        elapsed < Duration::from_secs(2),
        "scrub_list took {elapsed:?} on 1 MiB input"
    );
    // Verify cached offsets preserve leftmost-longest tie-breaking across mixed hits.
    assert_eq!(
        scrub_list(
            "pref pref-longer mid-tok pref-longer pref",
            vec!["pref".into(), "pref-longer".into(), "mid-tok".into()],
        ),
        "[redacted] [redacted] [redacted] [redacted] [redacted]"
    );
}

#[test]
fn redact_skips_nonsensitive_standard_runtime_headers() {
    let url = "https://redact-std-hdrs-3c9e.example.test";
    let _guard = ClearOnDrop(url.into());
    sync_runtime_record(
        url,
        &StoredRecord {
            headers: vec![
                ("Content-Type".into(), "application/json".into()),
                ("Accept".into(), "text/html".into()),
                ("Accept-Language".into(), "en-US".into()),
                ("Accept-Encoding".into(), "gzip".into()),
                ("User-Agent".into(), "wings-agent".into()),
                ("Host".into(), "gw.example.test".into()),
                ("Connection".into(), "keep-alive".into()),
                ("CF-Access-Client-Secret".into(), "hdr-secret-4242".into()),
            ],
            ..Default::default()
        },
    );
    let client = client_with(url, "conn-tok-1111", false);
    let msg = "application/json text/html en-US gzip wings-agent gw.example.test keep-alive hdr-secret-4242";
    assert_eq!(
        client.redact(msg),
        "application/json text/html en-US gzip wings-agent gw.example.test keep-alive [redacted]"
    );
}

#[test]
fn redact_scrubs_vendor_tokens_pem_and_bidi_split_without_breaking_json() {
    let client = client_with("", "exact-secret-9999", false);
    let sk = ["sk", "proj", "0123456789abcdef"].join("-");
    let sk_dot = ["sk", "abc.def012345678"].join("-");
    let ghp = ["ghp", "0123456789abcdef"].join("_");
    let gh_pat = ["github", "pat", "0123456789_abcdef"].join("_");
    let aws = ["AK", "IA0123456789ABCDEF"].join("");
    let xoxb = ["xox", "b-0123456789-abcd"].join("");
    let xoxp = ["xox", "p-0123456789-abcd"].join("");
    let xoxa = ["xox", "a-0123456789-abcd"].join("");
    let xoxr = ["xox", "r-0123456789-abcd"].join("");
    let xoxs = ["xox", "s-0123456789-abcd"].join("");
    let xoxe = ["xox", "e-1-0123456789-abcd"].join("");
    let xoxc = ["xox", "c-0123456789-abcd"].join("");
    let xoxd = ["xox", "d-abcd%2F0123%2B4567%3D%3D"].join("");
    let jwt = ["eyJhbGciOiJIUzI1NiJ9", "eyJzdWIiOiIxMjMifQ", "sigval1234"].join(".");
    let pem_rsa = format!(
        "{}\nMIIEowIBAAKCAQEA\n{}",
        ["-----BEGIN ", "RSA PRIVATE KEY-----"].join(""),
        ["-----END ", "RSA PRIVATE KEY-----"].join("")
    );
    let pem_ec = format!(
        "{}\nMHcCAQEE\n{}",
        ["-----BEGIN ", "EC PRIVATE KEY-----"].join(""),
        ["-----END ", "EC PRIVATE KEY-----"].join("")
    );
    let pem_openssh = format!(
        "{}\nb3BlbnNzaC1rZXk=\n{}",
        ["-----BEGIN ", "OPENSSH PRIVATE KEY-----"].join(""),
        ["-----END ", "OPENSSH PRIVATE KEY-----"].join("")
    );
    let pem_pgp = format!(
        "{}\nVersion: GnuPG\n\nlQHY\n{}",
        ["-----BEGIN ", "PGP PRIVATE KEY BLOCK-----"].join(""),
        ["-----END ", "PGP PRIVATE KEY BLOCK-----"].join("")
    );
    let pem_header_only = ["-----BEGIN ", "PRIVATE KEY-----"].join("");

    for tok in [
        &sk,
        &sk_dot,
        &ghp,
        &gh_pat,
        &aws,
        &xoxb,
        &xoxp,
        &xoxa,
        &xoxr,
        &xoxs,
        &xoxe,
        &xoxc,
        &xoxd,
        &jwt,
        &pem_rsa,
        &pem_ec,
        &pem_openssh,
        &pem_pgp,
    ] {
        assert!(Client::has_credential_shape(tok), "missed shape: {tok:?}");
        assert_eq!(
            client.redact(&format!("err {tok} ok")),
            "err [redacted] ok",
            "failed to scrub: {tok:?}"
        );
    }
    assert!(Client::has_credential_shape(&pem_header_only));
    assert_eq!(client.redact(&pem_header_only), "[redacted]");
    assert_eq!(
        client.redact(&format!("err {pem_header_only}\nMIIEtruncated")),
        "err [redacted]"
    );

    // Trailing punctuation on vendor tokens and JWTs is preserved.
    assert_eq!(client.redact(&format!("key {sk}.")), "key [redacted].");
    assert_eq!(client.redact(&format!("jwt {jwt}.")), "jwt [redacted].");

    // Bidi, zero-width, BOM, soft-hyphen, and NUL-split tokens & exact secrets are scrubbed.
    for split in [
        format!("sk-\u{202e}{}", "0123456789abcdef"),
        format!("sk\u{200b}-{}", "0123456789abcdef"),
        format!("ghp_\u{200f}{}", "0123456789abcdef"),
        format!("github_pat\u{00ad}_{}", "0123456789_abcdef"),
        "AK\u{2066}IA0123456789\u{2069}ABCDEF".to_owned(),
        "xox\u{feff}b-0123456789-abcd".to_owned(),
        format!("sk-\x00{}", "0123456789abcdef"),
        "exact-\u{200b}secret-9999".to_owned(),
        format!(
            "{}\u{202e}{}\nMIIE\n{}",
            "-----BEGIN ",
            "RSA PRIVATE KEY-----",
            ["-----END ", "RSA PRIVATE KEY-----"].join("")
        ),
    ] {
        let out = client.redact(&format!("pre {split} post"));
        assert_eq!(out, "pre [redacted] post", "split leaked: {split:?}");
    }

    // JSON quoting and escaping stay valid across vendor keys, PEM blocks (full & truncated),
    // assignments with escaped quotes/backslashes, URLs, and SSH targets.
    let pem_json = format!(
        "{}\\nMIIEow\\n{}",
        ["-----BEGIN ", "RSA PRIVATE KEY-----"].join(""),
        ["-----END ", "RSA PRIVATE KEY-----"].join("")
    );
    let pem_trunc = format!(
        "{}\\nMIIEtruncated",
        ["-----BEGIN ", "PRIVATE KEY-----"].join("")
    );
    let bidi_sk = "sk-\u{202e}0123456789abcdef";
    let payload = format!(
        r#"{{"sk":"{sk}","gh":"{gh_pat}","aws":"{aws}","pem":"{pem_json}","trunc":"{pem_trunc}","password":"a\"b","msg":"token=abc\"keep","bs":"token=abc\\","url":"https://u:pw@h/x?token=s1&ok=1","ssh":"u@h:pw1","bidi":"{bidi_sk}","ok":true,"n":7,"empty":null}}"#
    );
    let scrubbed = Client::redact_credential_shapes(&payload);
    let val: serde_json::Value =
        serde_json::from_str(&scrubbed).unwrap_or_else(|e| panic!("invalid json: {e}: {scrubbed}"));
    assert_eq!(val["sk"], "[redacted]");
    assert_eq!(val["gh"], "[redacted]");
    assert_eq!(val["aws"], "[redacted]");
    assert_eq!(val["pem"], "[redacted]");
    assert_eq!(val["trunc"], "[redacted]");
    assert_eq!(val["password"], "[redacted]");
    assert_eq!(val["msg"], "token=[redacted]\"keep");
    assert_eq!(val["bs"], "token=[redacted]");
    assert_eq!(val["url"], "https://u:[redacted]@h/x?token=[redacted]&ok=1");
    assert_eq!(val["ssh"], "u@h:[redacted]");
    assert_eq!(val["bidi"], "[redacted]");
    assert_eq!(val["ok"], true);
    assert_eq!(val["n"], 7);
    assert!(val["empty"].is_null());

    // Normal text, public certs, ZWJ emoji, short prefixes, emails, ports, and benign JSON stay intact.
    let cert = "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----";
    for safe in [
        "hello world 123",
        "email alice@example.com about deploy",
        "ssh alice@example.com:2222",
        "alice@example.com: see notes",
        "safe disk-12345 task-runner sk-SK",
        "not_sk-0123456789abcdef",
        "token=null password=false secret=undefined api_key=true next=1",
        "GET https://example.test/api/v1/items?page=2&limit=10",
        "emoji \u{1f468}\u{200d}\u{1f469} ok",
        "token=[redacted] key=[REDACTED]",
        cert,
        r#"{"user":"alice","email":"alice@example.com","token":null,"code":500,"items":[1,2]}"#,
    ] {
        assert!(
            !Client::has_credential_shape(safe),
            "false positive: {safe}"
        );
        assert_eq!(client.redact(safe), safe, "altered benign text: {safe}");
    }

    // Both `[redacted]` and `[REDACTED]` are recognized and scrub_literals skips placeholders when requested.
    let once = Client::redact_credential_shapes(&format!("token={sk}"));
    assert_eq!(once, "token=[redacted]");
    assert!(!Client::has_credential_shape(&once));
    assert_eq!(Client::redact_credential_shapes(&once), once);
    assert_eq!(
        Client::redact_credential_shapes("token=[redacted]extra"),
        "token=[redacted]"
    );
    assert_eq!(
        Client::redact_credential_shapes(r#"token="[redacted] ok"#),
        r#"token="[redacted] ok"#
    );
    assert_eq!(
        Client::redact_credential_shapes(
            r#"Authorization: Digest username="u", response="dig-resp-val" ok"#
        ),
        "Authorization: Digest [redacted] ok"
    );
    assert_eq!(
        Client::redact_credential_shapes("Cookie: sid=c1; csrf=c2 ok"),
        "Cookie: [redacted] ok"
    );
    assert_eq!(
        Client::redact_credential_shapes("https://example.com/cb%3Ftoken%3Dxyz987"),
        "https://example.com/cb%3Ftoken%3D[redacted]"
    );
    assert_eq!(
        Client::scrub_literals(
            "err [redacted] [redacted]-tail",
            &["dact", "[redacted]-tail"],
            true
        ),
        "err [redacted] [redacted]"
    );

    // Linear-time guard on adversarial inputs.
    for adv in [
        "-sk-".repeat(20_000),
        "-eyJ".repeat(20_000),
        " ".repeat(100_000),
        "-----BEGIN ".repeat(20_000),
        "token=\"a ".repeat(20_000),
        "http://u:p,r=".repeat(20_000),
        "Authorization: Digest a=\"b ".repeat(10_000),
    ] {
        let t0 = Instant::now();
        let _ = Client::redact_credential_shapes(&adv);
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "slow redact on len {}",
            adv.len()
        );
    }
}
