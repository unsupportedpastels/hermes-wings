use super::*;
use wings_platform::audio_in::real_audio_in_denied;
use wings_protocol::credentials::{CryptoBackend, os_keychain_denied};
use wings_webview::{WebViewHost, guards::real_web_view_denied};

#[cfg(test)]
// wings:loopback-only
pub(crate) type TestPeer = ::std::net::TcpStream;

/// A timed-out probe can release a stalled peer before it ever connects.
pub(crate) fn accept_until(
    listener: &std::net::TcpListener,
    stop: impl Fn() -> bool,
) -> Option<TestPeer> {
    use std::time::{Duration, Instant};
    let wait = Duration::from_secs(10);
    let deadline = Instant::now() + wait;
    listener.set_nonblocking(true).unwrap();
    while !stop() {
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false).unwrap();
                stream.set_read_timeout(Some(wait)).unwrap();
                stream.set_write_timeout(Some(wait)).unwrap();
                return Some(stream);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(Instant::now() < deadline, "no request within {wait:?}");
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(e) => panic!("accept failed: {e}"),
        }
    }
    None
}

pub(crate) fn accept_request(listener: &std::net::TcpListener) -> TestPeer {
    accept_until(listener, || false).unwrap()
}

fn sv(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn install_test_guards_blocks_webview_and_keychain() {
    install_test_guards();
    assert!(real_web_view_denied());
    assert!(os_keychain_denied());
    assert!(real_audio_in_denied());
    assert!(
        !register_production_keychain(),
        "register_production_keychain must be a no-op when OS keychain is denied"
    );
    let hit = std::panic::catch_unwind(|| {
        let _ = wings_platform::keychain::OsKeychainBackend.encrypt("acct", "secret");
    });
    assert!(hit.is_err(), "real OS keychain must panic under test");
}

#[test]
fn composes_all_twelve_library_crates_and_zero_webviews() {
    install_test_guards();
    let crates = composed_crates();
    assert_eq!(crates.len(), 12);
    assert_eq!(crates[0], "wings-protocol");
    assert_eq!(crates[11], "wings-platform");
    assert!(platform_entrypoint().contains("application"));

    let host = WebViewHost::new();
    assert_eq!(host.view_count(), 0);
    assert!(!host.is_mounted());
    let summary = startup_summary(&RuntimeOptions::default(), host.view_count());
    assert!(summary.contains("webviews=0"));
    assert!(summary.contains("crates=12"));
}

#[test]
fn parse_args_handles_all_supported_flags() {
    install_test_guards();
    let defaults = parse_args(&[]);
    assert_eq!(defaults, RuntimeOptions::default());
    assert!(defaults.single_instance_enabled);
    assert_eq!(defaults.theme_mode, ThemeMode::Dark);

    let parsed = parse_args(&sv(&[
        "--gateway",
        "http://127.0.0.1:8642",
        "--token-env=HERMES_TEST_TOKEN",
        "--webapp-dir",
        "dist-webapp",
        "--theme",
        "light",
        "--fixture",
        "--no-single-instance",
        "--check-startup",
    ]));
    assert_eq!(parsed.parse_error, None);
    assert_eq!(parsed.gateway_url.as_deref(), Some("http://127.0.0.1:8642"));
    assert_eq!(parsed.token_env.as_deref(), Some("HERMES_TEST_TOKEN"));
    assert_eq!(parsed.webapp_dir, Some(PathBuf::from("dist-webapp")));
    assert_eq!(parsed.theme_mode, ThemeMode::Light);
    assert!(parsed.fixture_mode);
    assert!(!parsed.single_instance_enabled);
    assert!(parsed.headless_smoke);

    let version = parse_args(&sv(&["--version"]));
    assert!(version.show_version);
    assert!(version.parse_error.is_none());

    let help = parse_args(&sv(&["--help"]));
    assert!(help.show_help);
    assert!(help.parse_error.is_none());
}

#[test]
fn parse_args_reports_invalid_flags_without_panicking() {
    install_test_guards();
    assert!(parse_args(&sv(&["--unknown"])).parse_error.is_some());
    assert!(parse_args(&sv(&["--gateway"])).parse_error.is_some());
    assert!(parse_args(&sv(&["--gateway="])).parse_error.is_some());
    assert!(parse_args(&sv(&["--theme", "sepia"])).parse_error.is_some());
    assert!(parse_args(&sv(&["--webapp-dir"])).parse_error.is_some());
    assert!(
        parse_args(&sv(&["--check-startup=1"]))
            .parse_error
            .is_some()
    );

    let launch_services = parse_args(&sv(&["-psn_0_12345", "--check-startup"]));
    assert_eq!(launch_services.parse_error, None);
    assert!(launch_services.headless_smoke);
}

#[test]
fn parse_args_accepts_hermes_deep_links_and_redacts_rejected_urls() {
    install_test_guards();
    let ok = parse_args(&sv(&["hermes://open?token=topsecret123#frag"]));
    assert_eq!(ok.parse_error, None);
    let upper = parse_args(&sv(&["HERMES://session/42?code=abc"]));
    assert_eq!(upper.parse_error, None);
    let with_fixture = parse_args(&sv(&["--fixture", "hermes://open?token=topsecret123"]));
    assert_eq!(with_fixture.parse_error, None);
    assert!(with_fixture.fixture_mode && with_fixture.fixture_path.is_none());

    for bad in [
        "hermes://",
        "hermes://open\nbad?token=topsecret123#frag",
        "hermes://user:pass123@open bad?token=topsecret123",
        "https://user:pass123@example.test/cb?token=topsecret123#frag",
    ] {
        let err = parse_args(&sv(&[bad])).parse_error.unwrap();
        assert!(!err.contains("topsecret123"), "leaked query in {err}");
        assert!(!err.contains("pass123"), "leaked userinfo in {err}");
        assert!(!err.contains("frag"), "leaked fragment in {err}");
    }
}

#[test]
fn parse_args_gates_hermes_dev_deep_link_to_debug_assertions() {
    install_test_guards();
    let dev = "HeRmEs-DeV://plugin/install?repo=Owner/Pkg&token=devsecret99#frag";
    assert_eq!(matched_hermes_scheme(dev, true), Some("hermes-dev://"));
    assert_eq!(matched_hermes_scheme(dev, false), None);
    assert!(is_valid_deep_link_with_dev(dev, true));
    assert!(!is_valid_deep_link_with_dev(dev, false));
    assert!(!is_valid_deep_link_with_dev("hermes-dev://", true));
    assert!(!is_valid_deep_link_with_dev("hermes-dev://a b", true));
    assert_eq!(has_hermes_scheme(dev), cfg!(debug_assertions));
    assert_eq!(is_valid_deep_link(dev), cfg!(debug_assertions));

    let parsed = parse_args(&sv(&[dev]));
    if cfg!(debug_assertions) {
        assert_eq!(parsed.parse_error, None);
        let bare = parse_args(&sv(&["hermes-dev://"])).parse_error.unwrap();
        assert!(bare.contains("invalid deep link"));
        let bad = parse_args(&sv(&["hermes-dev://open bad?token=devsecret99#frag"]))
            .parse_error
            .unwrap();
        assert!(!bad.contains("devsecret99") && !bad.contains("frag"));
    } else {
        let err = parsed.parse_error.unwrap();
        assert!(err.starts_with("unknown argument:"));
        assert!(!err.contains("devsecret99") && !err.contains("frag"));
    }
}

#[test]
fn parse_args_redacts_query_after_at_with_non_port_colon() {
    install_test_guards();
    assert_eq!(
        redact_cli_arg("hermes://user:pass@host:notaport/p?secret=1"),
        "hermes://host:notaport/p"
    );
    assert_eq!(
        redact_cli_arg("hermes://open:bad?email=a@b&token=topsecret123"),
        "[redacted]"
    );
    for (raw, expected) in [
        ("hermes://user:p?ass@host/x?tok=1", "[redacted]"),
        ("hermes://user:p#ass@host/x#tok=1", "[redacted]"),
        ("hermes://\x1b[31mhost?tok=1", "hermes://host"),
        ("hermes:open?email=a@b&token=topsecret123", "[redacted]"),
        ("https://u:pw?x@h/api?t=1", "[redacted]"),
        ("https://u:pw#x@h/api#f", "[redacted]"),
        ("https://u:pw/s?x@h/api", "[redacted]"),
        ("hermes://u:pw\x1b[?25l@h", "[redacted]"),
        ("hermes://u:pw\x1b[?25@h", "[redacted]"),
        ("hermes://u:pw\x1b[31@h", "hermes://h"),
        ("hermes://[foo?x=@topsecret123", "[redacted]"),
        ("https://h\x1b[?t=SECRET_TOK", "https://h["),
        ("https://h\x1b[#f=SECRET_TOK", "https://h["),
        ("h\x1b[?t=SECRET_TOK", "h["),
        ("https://h\u{009b}?t=SECRET_TOK", "https://h"),
        ("https://h\u{009b}#f=SECRET_TOK", "https://h"),
        ("SECRET_PW:80?@h", "[redacted]"),
        ("https://SECRET_PW:80?@h", "[redacted]"),
        ("SECRET_PW:+80/api?@h", "[redacted]"),
        ("u:SECRET_PW://h?@x", "[redacted]"),
        ("https://[u:SECRET_PW]?@h", "[redacted]"),
    ] {
        assert_eq!(redact_cli_arg(raw), expected, "input={raw:?}");
    }
    for u in ["127.0.0.1:8642/api", "https://127.0.0.1:8642/api"] {
        assert_eq!(redact_cli_arg(&format!("{u}?email=a@b&tok=SECRET_TOK")), u);
    }
    for keep in [
        "--gateway=https://gateway.example.test",
        "hermes:open",
        "[::1]:8080/api",
        "https://[::1]:8080/docs/user@example.com",
    ] {
        assert_eq!(redact_cli_arg(keep), keep);
    }
    let https_err = parse_args(&sv(&["https://a:b@c?tok=1"]))
        .parse_error
        .unwrap();
    assert_eq!(https_err, "unknown argument: https://c");
    let opaque_err = parse_args(&sv(&["hermes:open?email=a@b&token=topsecret123"]))
        .parse_error
        .unwrap();
    assert_eq!(opaque_err, "unknown argument: [redacted]");
    for bad in [
        "hermes://user:pass@host:notaport/p bad?secret=1#frag",
        "hermes://open:bad x?email=a@b&token=topsecret123#frag",
        "hermes://[::1:bad x?x=@topsecret123",
        "--foo:bar?x=@topsecret123",
        "--foo:bar?@topsecret123",
    ] {
        let err = parse_args(&sv(&[bad])).parse_error.unwrap();
        for leak in [
            "secret=1",
            "topsecret123",
            "email=",
            "frag",
            "@",
            "user",
            "pass",
        ] {
            assert!(!err.contains(leak), "leaked {leak} in {err} from {bad}");
        }
    }
}

#[test]
fn version_and_help_text_are_populated() {
    install_test_guards();
    let ver = version_line();
    assert!(ver.contains(APP_NAME));
    assert!(ver.contains(wings_protocol::BASELINE_REV));
    let help = help_text();
    assert!(help.contains("--check-startup"));
    assert!(help.contains("--gateway"));
    assert!(help.contains("--webapp-dir"));
    assert!(help.contains("--no-single-instance"));
    assert!(help.contains("--theme"));
    assert!(help.contains("--skin"));
}

#[test]
fn parse_args_validates_skin_flag_and_formats_summary() {
    install_test_guards();
    let defaults = parse_args(&[]);
    assert_eq!(defaults.skin, "portal");
    assert!(startup_summary(&defaults, 0).contains("skin=portal"));

    let noir = parse_args(&sv(&["--skin", "noir"]));
    assert_eq!(noir.parse_error, None);
    assert_eq!(noir.skin, "noir");
    assert!(startup_summary(&noir, 0).contains("skin=noir"));

    let mono = parse_args(&sv(&["--skin=MONO"]));
    assert_eq!(mono.parse_error, None);
    assert_eq!(mono.skin, "mono");

    let bogus = parse_args(&sv(&["--skin", "bogus"]));
    let err = bogus.parse_error.expect("bogus skin must fail");
    assert!(err.contains("portal") && err.contains("noir") && err.contains("mono"));
    assert!(parse_args(&sv(&["--skin"])).parse_error.is_some());
    assert!(parse_args(&sv(&["--skin="])).parse_error.is_some());
}

#[test]
fn startup_parse_args_rejects_empty_fixture_and_value_flags() {
    install_test_guards();
    let inline_empty = parse_args(&sv(&["--fixture="]));
    let separate_empty = parse_args(&sv(&["--fixture", ""]));
    assert_eq!(separate_empty, inline_empty);
    assert!(separate_empty.parse_error.is_some());
    assert!(!separate_empty.fixture_mode);
    assert_eq!(separate_empty.fixture_path, None);

    let trailing_empty = parse_args(&sv(&["--fixture", "", "--check-startup"]));
    assert_eq!(trailing_empty.parse_error, inline_empty.parse_error);
    assert_eq!(trailing_empty.fixture_path, None);

    let bare = parse_args(&sv(&["--fixture"]));
    assert_eq!(bare.parse_error, None);
    assert!(bare.fixture_mode);
    assert_eq!(bare.fixture_path, None);

    let followed_by_flag = parse_args(&sv(&["--fixture", "--check-startup"]));
    assert_eq!(followed_by_flag.parse_error, None);
    assert!(followed_by_flag.fixture_mode);
    assert_eq!(followed_by_flag.fixture_path, None);
    assert!(followed_by_flag.headless_smoke);

    for flag in [
        "--gateway",
        "--token-env",
        "--webapp-dir",
        "--fonts-dir",
        "--state",
        "--size",
        "--exit-after-ms",
        "--theme",
        "--skin",
    ] {
        assert!(
            parse_args(&sv(&[&format!("{flag}=")]))
                .parse_error
                .is_some(),
            "{flag}= must fail"
        );
        assert!(
            parse_args(&sv(&[flag, ""])).parse_error.is_some(),
            "{flag} \"\" must fail"
        );
    }
}

#[gpui::test]
fn live_client_connect_connection_clears_rename_and_delete(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let opts = RuntimeOptions::default();
    let window = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    let mut vcx = gpui::VisualTestContext::from_window(window.into(), cx);
    window
        .update(&mut vcx, |ws, window, cx| {
            ws.rename = Some(rename_modal::RenameSessionState::new(
                "sess-1".into(),
                "Old Title".into(),
            ));
            ws.rename_input
                .update(cx, |i, cx| i.set_text("Draft Title", cx));
            ws.delete = Some(delete_modal::DeleteSessionState::new(
                "sess-1".into(),
                "Old Title".into(),
            ));
            let conn = wings_protocol::api::Connection {
                url: "http://127.0.0.1:18643".into(),
                ..Default::default()
            };
            ws.connect_connection(conn, window, cx);
            assert!(ws.rename.is_none());
            assert!(ws.delete.is_none());
            assert!(ws.rename_input.read(cx).text().is_empty());
        })
        .expect("connect_connection");
}
