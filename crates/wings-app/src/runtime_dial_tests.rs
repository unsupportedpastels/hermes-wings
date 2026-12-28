//! Unit tests for `runtime::dial_client` reconnect vs. gateway-switch transitions.

use serde_json::json;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedReceiver;
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::{Client, Phase};

fn take_roster_id(rx: &mut UnboundedReceiver<Command>) -> u64 {
    let mut found = None;
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, .. } = cmd
            && method == "profiles.list"
        {
            found = Some(id);
        }
    }
    found.expect("profiles.list RPC")
}

fn bring_online(client: &mut Client, rx: &mut UnboundedReceiver<Command>) -> u64 {
    client.event(Event::Connecting(String::new()));
    client.event(Event::Connected);
    assert_eq!(client.phase, Phase::Online);
    take_roster_id(rx)
}

fn hermes_roster() -> serde_json::Value {
    json!({
        "profiles": [{
            "name": "hermes",
            "is_default": true,
            "canonical_session": null,
            "worker_session": null,
            "last_session": null
        }]
    })
}

fn conn(url: &str, token: &str) -> Connection {
    Connection {
        url: url.into(),
        token: token.into(),
        ..Default::default()
    }
}

#[test]
fn dial_client_retargets_same_url_and_disconnects_on_gateway_change() {
    crate::install_test_guards();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut client = Client::new(tx);

    // Connect to Gateway A, receive empty roster (disarming adoption), then disconnect.
    super::dial_client(&mut client, conn("https://a.example", "tok-a1"));
    assert!(matches!(rx.try_recv(), Ok(Command::Connect(c)) if c.url == "https://a.example"));
    let rid_a1 = bring_online(&mut client, &mut rx);
    client.event(Event::Result {
        id: rid_a1,
        result: Ok(json!({ "profiles": [] })),
    });
    assert_eq!(client.profile(), "default");
    client.event(Event::Disconnected("drop".into()));
    assert_eq!(client.phase, Phase::Lost);

    // Reconnecting to the same gateway URL (with trailing slash) retargets in place,
    // preserving the monotonic roster guard so adoption remains disarmed.
    super::dial_client(&mut client, conn("https://a.example/", "tok-a2"));
    assert!(matches!(rx.try_recv(), Ok(Command::Connect(c)) if c.token == "tok-a2"));
    let rid_a2 = bring_online(&mut client, &mut rx);
    client.event(Event::Result {
        id: rid_a2,
        result: Ok(hermes_roster()),
    });
    assert_eq!(client.profile(), "default");
    assert!(rx.try_recv().is_err());

    // A one-use ticket query on the same gateway URL also retargets without disconnecting.
    client.event(Event::Disconnected("drop".into()));
    super::dial_client(&mut client, conn("https://a.example/?ticket=2", "tok-a3"));
    assert!(matches!(rx.try_recv(), Ok(Command::Connect(c)) if c.token == "tok-a3"));

    // Switching directly from an empty-roster Lost gateway to Gateway B with empty profile
    // must disconnect first so `roster_seen` is cleared and Gateway B's default is adopted.
    let (tx2, mut rx2) = tokio::sync::mpsc::unbounded_channel();
    let mut c2 = Client::new(tx2);
    super::dial_client(&mut c2, conn("https://a.example", "tok-a1"));
    assert!(matches!(rx2.try_recv(), Ok(Command::Connect(c)) if c.url == "https://a.example"));
    let rid_empty = bring_online(&mut c2, &mut rx2);
    c2.event(Event::Result {
        id: rid_empty,
        result: Ok(json!({ "profiles": [] })),
    });
    assert!(c2.agent_profiles().is_empty());
    c2.event(Event::Disconnected("drop".into()));
    assert_eq!(c2.phase, Phase::Lost);
    super::dial_client(&mut c2, conn("https://b.example", "tok-b1"));
    assert!(matches!(rx2.try_recv(), Ok(Command::Disconnect)));
    assert!(matches!(rx2.try_recv(), Ok(Command::Connect(c)) if c.url == "https://b.example"));
    let rid_b = bring_online(&mut c2, &mut rx2);
    c2.event(Event::Result {
        id: rid_b,
        result: Ok(hermes_roster()),
    });
    assert_eq!(c2.profile(), "hermes");
    assert!(matches!(rx2.try_recv(), Ok(Command::Connect(c)) if c.profile == "hermes"));

    // Switching URL with empty profile does not carry a non-default profile across gateways.
    let (tx3, mut rx3) = tokio::sync::mpsc::unbounded_channel();
    let mut c3 = Client::new(tx3);
    let mut named = conn("https://a.example", "tok-a");
    named.profile = "two".into();
    super::dial_client(&mut c3, named);
    let _ = rx3.try_recv();
    c3.phase = Phase::Lost;
    super::dial_client(&mut c3, conn("https://b.example", "tok-b"));
    assert!(matches!(rx3.try_recv(), Ok(Command::Disconnect)));
    assert!(matches!(rx3.try_recv(), Ok(Command::Connect(c)) if c.profile == "default"));
    assert_eq!(c3.profile(), "default");
}

#[test]
fn dial_client_normalizes_host_case_default_ports_and_fragments() {
    crate::install_test_guards();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut client = Client::new(tx);
    super::dial_client(&mut client, conn("https://GW.Example:443", "tok-1"));
    let _ = rx.try_recv();
    let _ = bring_online(&mut client, &mut rx);
    client.new_tab();
    assert_eq!(client.tabs.len(), 2);
    while rx.try_recv().is_ok() {}

    for (url, tok) in [
        ("https://gw.example", "tok-2"),
        ("HTTPS://GW.Example:443/?ticket=9#frag", "tok-3"),
        ("https://gw.example#frag", "tok-4"),
        ("https://gw.example", "tok-5"),
    ] {
        client.event(Event::Disconnected("drop".into()));
        assert_eq!(client.phase, Phase::Lost);
        super::dial_client(&mut client, conn(url, tok));
        assert!(
            matches!(rx.try_recv(), Ok(Command::Connect(c)) if c.token == tok && !c.url.contains('#')),
            "expected retarget Connect without fragment for {url}"
        );
        assert!(
            client.gateway_url().is_some(),
            "gateway_url cleared after {url}"
        );
        assert_eq!(client.tabs.len(), 2);
        client.event(Event::Connecting(String::new()));
        client.event(Event::Connected);
        while rx.try_recv().is_ok() {}
    }

    // Default HTTP port :80 retargets without disconnecting.
    let (tx_http, mut rx_http) = tokio::sync::mpsc::unbounded_channel();
    let mut ch = Client::new(tx_http);
    super::dial_client(&mut ch, conn("http://127.0.0.1:80", "h1"));
    let _ = rx_http.try_recv();
    let _ = bring_online(&mut ch, &mut rx_http);
    ch.new_tab();
    assert_eq!(ch.tabs.len(), 2);
    while rx_http.try_recv().is_ok() {}
    ch.event(Event::Disconnected("drop".into()));
    super::dial_client(&mut ch, conn("http://127.0.0.1", "h2"));
    assert!(matches!(rx_http.try_recv(), Ok(Command::Connect(c)) if c.token == "h2"));
    assert_eq!(ch.tabs.len(), 2);

    // Distinct port, distinct path, and userinfo URLs must still disconnect and reset tabs.
    for target in [
        "https://gw.example:8443",
        "https://gw.example/other",
        "https://user:pass@gw.example",
    ] {
        let (tx_d, mut rx_d) = tokio::sync::mpsc::unbounded_channel();
        let mut cd = Client::new(tx_d);
        super::dial_client(&mut cd, conn("https://gw.example", "d1"));
        let _ = rx_d.try_recv();
        let _ = bring_online(&mut cd, &mut rx_d);
        cd.new_tab();
        assert_eq!(cd.tabs.len(), 2);
        while rx_d.try_recv().is_ok() {}
        cd.event(Event::Disconnected("drop".into()));
        super::dial_client(&mut cd, conn(target, "d2"));
        assert!(matches!(rx_d.try_recv(), Ok(Command::Disconnect)));
        assert!(matches!(rx_d.try_recv(), Ok(Command::Connect(c)) if c.url == target));
        assert_eq!(cd.tabs.len(), 1);
    }
}

#[test]
fn redact_display_url_never_leaks_query_or_fragment_after_at() {
    crate::install_test_guards();
    let u = super::redact_display_url;
    for (raw, want) in [
        ("hermes:open?email=a@b&token=topsecret123", "hermes:open"),
        ("HERMES:open?email=a@b&token=topsecret123", "HERMES:open"),
        ("hermes:open#frag@topsecret123", "hermes:open"),
        ("--foo:bar?x=@topsecret123", "--foo:bar"),
        ("user:p?ass@host", "[redacted]"),
        ("user:p#ass@host", "[redacted]"),
        ("user:p?ass@host:8443/x?tok=1", "[redacted]"),
        ("alice:pw?val@127.0.0.1:8642/api?k=1", "[redacted]"),
        ("alice:pw#val@127.0.0.1:8642/api?k=1", "[redacted]"),
        ("u:pw/s?x@h/api", "[redacted]"),
        ("hermes:u:pw?x@host", "[redacted]"),
        ("hermes:pw/s?x@host", "[redacted]"),
        ("hermes:pass bad?x@host", "[redacted]"),
        ("hermes://user:p?ass@host/x?tok=1", "hermes://[redacted]"),
        ("hermes://user:p#ass@host/x#tok=1", "hermes://[redacted]"),
        ("hermes://u:pw\x1b[?25l@h", "hermes://[redacted]"),
        ("https://hermes:open?email=a@b", "https://[redacted]"),
        (
            "hermes://open:bad?email=a@b&token=topsecret123",
            "hermes://[redacted]",
        ),
        (
            "hermes://user:pass bad?email=a@b&token=topsecret123#frag",
            "hermes://[redacted]",
        ),
        ("hermes://[::1:bad?x=@topsecret123", "hermes://[redacted]"),
        ("https://open:bad?@topsecret123/api", "https://[redacted]"),
        (
            "https://open:bad#email=a@b&token=topsecret123",
            "https://[redacted]",
        ),
        ("https://u:pw?x@h/api?t=1", "https://[redacted]"),
        ("https://u:pw#x@h/api#f", "https://[redacted]"),
        ("https://u:pw/s?x@h/api", "https://[redacted]"),
        ("https://u:p/s@h/api?email=a@b&token=sec", "https://h/api"),
        ("https://h:8080/api?e=a@b&token=sec", "https://h:8080/api"),
        (
            "hermes://user:pass@open/path?email=a@b&token=sec",
            "hermes://open/path",
        ),
    ] {
        assert_eq!(u(raw), want, "{raw}");
    }
}

#[test]
fn redact_display_url_closes_fuzz_findings_and_preserves_benign_urls() {
    crate::install_test_guards();
    let u = super::redact_display_url;
    for (raw, want) in [
        ("https://h\x1b[?t=SECRET_TOK", "https://h["),
        ("https://h\x1b[#f=SECRET_TOK", "https://h["),
        ("h\x1b[?t=SECRET_TOK", "h["),
        ("https://h\u{009b}?t=SECRET_TOK", "https://h"),
        ("u:SECRET_PW://@h", "[redacted]"),
        ("u:SECRET_PW://x@h", "[redacted]"),
        ("u:SECRET_PW:/\x00/h@x", "[redacted]"),
        ("--url=u:SECRET_PW://@h", "--url=[redacted]"),
        ("--u:SECRET_PW=https://h", "[redacted]"),
        ("u:SECRET_PW\x1b]8;;http://x\x1b\\@h", "[redacted]"),
        ("https://[u:SECRET_PW]/a@b", "https://b"),
        ("https://[u:SECRET_PW]/a@b?@c", "https://b"),
        ("https://[]/a@b", "https://b"),
        ("u:SECRET_PW\u{009b}0@h", "h"),
        ("https://u:SECRET_PW\x1b[0@h", "https://h"),
        ("hermes://u:SECRET_PW\x1b[?25@h", "hermes://[redacted]"),
        ("https://u:SECRET_PW?\x1b[0@h", "https://[redacted]"),
        ("u:SECRET_PW://h?@x", "[redacted]"),
        ("u:SECRET_PW://h#@x", "[redacted]"),
        ("https://[u:SECRET_PW]?@h", "https://[redacted]"),
    ] {
        let got = u(raw);
        assert_eq!(got, want, "{raw:?}");
        assert!(!got.contains("SECRET_"), "leaked secret for {raw:?}: {got}");
        assert!(
            !got.chars().any(char::is_control),
            "leaked ctrl for {raw:?}"
        );
    }
    for (raw, want) in [
        (
            "https://gateway.example.test/path",
            "https://gateway.example.test/path",
        ),
        (
            "http://example.com:8080/v1/health",
            "http://example.com:8080/v1/health",
        ),
        ("ws://127.0.0.1:8642/ws", "ws://127.0.0.1:8642/ws"),
        (
            "wss://gw.example.com:8443/stream",
            "wss://gw.example.com:8443/stream",
        ),
        ("hermes:open", "hermes:open"),
        ("hermes://open/session/123", "hermes://open/session/123"),
        ("--fixture", "--fixture"),
        (
            "--gateway=https://gateway.example.test",
            "--gateway=https://gateway.example.test",
        ),
        ("127.0.0.1:8642/api", "127.0.0.1:8642/api"),
        ("[::1]:8080/api", "[::1]:8080/api"),
        (
            "https://[::1]:8080/docs/user@example.com",
            "https://[::1]:8080/docs/user@example.com",
        ),
        (
            "https://gateway.example.test/path?safe=1",
            "https://gateway.example.test/path",
        ),
        ("hermes:open?tab=chat", "hermes:open"),
        (
            "https://gateway.example.test/caf\u{00e9}/\u{65e5}\u{672c}\u{8a9e}",
            "https://gateway.example.test/caf\u{00e9}/\u{65e5}\u{672c}\u{8a9e}",
        ),
        ("--verbose", "--verbose"),
    ] {
        assert_eq!(u(raw), want, "benign {raw}");
    }
}

#[test]
fn redact_display_url_handles_repeated_flag_prefixes_linearly() {
    crate::install_test_guards();
    let u = super::redact_display_url;
    for (raw, want) in [
        (
            format!("{}https://u:SECRET_PW@h", "--a=".repeat(20_000)),
            "--a=[redacted]",
        ),
        (format!("{}a://b", "--=".repeat(20_000)), "--=[redacted]"),
        ("--a=--b=https://u:SECRET_PW@h".to_owned(), "--a=[redacted]"),
    ] {
        let t0 = Instant::now();
        let got = u(&raw);
        assert!(t0.elapsed() < Duration::from_secs(2), "slow redaction");
        assert_eq!(got, want);
        assert!(!got.contains("SECRET_PW"), "leaked secret: {got}");
    }
    assert_eq!(
        u("--gateway=https://gateway.example.test"),
        "--gateway=https://gateway.example.test"
    );
    assert_eq!(u("--url=u:SECRET_PW://@h"), "--url=[redacted]");
}

#[test]
fn coalesces_wakes_without_losing_or_reordering_events() {
    crate::install_test_guards();
    let (tx, inbox, ready) = super::Inbox::for_test();
    for id in 0..1000 {
        let result = Ok(serde_json::Value::Null);
        tx.send(Event::Result { id, result }).expect("send");
        inbox.wake.signal();
    }
    assert_eq!(ready.len(), 1);
    let mut seen = 0;
    while ready.try_recv().is_ok() {
        let n = inbox.drain(|e| {
            assert!(matches!(e, Event::Result { id, .. } if id == seen));
            seen += 1;
        });
        assert!(n <= super::MAX_DRAIN_EVENTS);
    }
    assert_eq!(seen, 1000);
    let (tx, inbox, ready, services) = super::Inbox::open();
    let (id, method, params) = (1, "offline".into(), serde_json::Value::Null);
    tx.send(Command::Rpc { id, method, params }).unwrap();
    ready.recv_blocking().expect("receive wake");
    let ok = |e| {
        matches!(
            e,
            Event::Result {
                id: 1,
                result: Err(_)
            }
        )
    };
    assert_eq!(inbox.drain(|e| assert!(ok(e))), 1);
    drop((tx, inbox, services));
    assert!(ready.is_empty() && ready.is_closed());
    let handle = super::RuntimeHandle::start();
    let ready = handle.ready().clone();
    let _ = handle.services().device();
    handle.shutdown();
    assert!(ready.is_closed());
}

#[test]
fn dial_client_offline_empty_profile_does_not_match_non_default_profile() {
    crate::install_test_guards();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut client = Client::new(tx);
    let mut writer = conn("https://a.example", "tok-w1");
    writer.profile = "writer".into();
    super::dial_client(&mut client, writer);
    assert!(matches!(rx.try_recv(), Ok(Command::Connect(c)) if c.profile == "writer"));
    let _ = bring_online(&mut client, &mut rx);
    while rx.try_recv().is_ok() {}

    // Redialing the exact same URL + explicit "writer" profile retargets in place.
    client.event(Event::Disconnected("drop".into()));
    let mut same_writer = conn("https://a.example/", "tok-w2");
    same_writer.profile = "writer".into();
    super::dial_client(&mut client, same_writer);
    assert!(
        matches!(rx.try_recv(), Ok(Command::Connect(c)) if c.profile == "writer" && c.token == "tok-w2")
    );
    let _ = bring_online(&mut client, &mut rx);
    while rx.try_recv().is_ok() {}

    // Redialing the same URL with an empty profile (effective "default") must disconnect
    // instead of silently retargeting onto non-default "writer".
    client.event(Event::Disconnected("drop".into()));
    super::dial_client(&mut client, conn("https://a.example", "tok-d1"));
    assert!(matches!(rx.try_recv(), Ok(Command::Disconnect)));
    assert!(
        matches!(rx.try_recv(), Ok(Command::Connect(c)) if c.profile == "default" && c.token == "tok-d1")
    );
    assert_eq!(client.profile(), "default");
}
