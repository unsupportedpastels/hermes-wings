use std::sync::atomic::{AtomicUsize, Ordering};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::dial::connect_by;
use super::*;

fn env_of(vars: &[(&str, &str)]) -> Rules {
    let vars: Vec<(String, String)> = vars
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    Rules::from_env(|name| vars.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone()))
}

fn used(rules: &Rules, url: &str, purpose: Use) -> String {
    let url = Url::parse(url).unwrap();
    rules
        .proxy_for(&url, purpose)
        .map_or("direct".to_owned(), |p| format!("{}:{}", p.host, p.port))
}

#[test]
fn both_kinds_of_connection_take_the_same_proxy_from_the_environment() {
    let rules = env_of(&[
        ("HTTPS_PROXY", "http://secure.test:1"),
        ("http_proxy", "plain.test:2"),
        ("ALL_PROXY", "socks5://any.test"),
    ]);
    assert_eq!(
        used(&rules, "https://hermes.test", Use::Request),
        "secure.test:1"
    );
    assert_eq!(
        used(&rules, "wss://hermes.test/api/ws", Use::Live),
        "secure.test:1"
    );
    assert_eq!(
        used(&rules, "http://hermes.test", Use::Request),
        "plain.test:2"
    );
    let all = env_of(&[("all_proxy", "socks5://any.test")]);
    assert_eq!(
        used(&all, "https://hermes.test", Use::Request),
        "any.test:1080"
    );
    assert_eq!(used(&all, "wss://hermes.test", Use::Live), "any.test:1080");
    let broken = env_of(&[("HTTPS_PROXY", "ftp://x.test"), ("NO_PROXY", ", ,:bad")]);
    assert_eq!(used(&broken, "wss://hermes.test", Use::Live), "direct");
}

#[test]
fn this_computer_is_always_direct() {
    let rules = env_of(&[("ALL_PROXY", "proxy.test:1")]);
    for local in [
        "ws://localhost:9119",
        "ws://hermes.localhost",
        "ws://127.0.0.1:1",
        "ws://[::1]:1",
        "ws://[::ffff:127.0.0.1]",
        "ws://[fe80::1]",
    ] {
        assert_eq!(used(&rules, local, Use::Live), "direct", "{local}");
        assert_eq!(used(&rules, local, Use::Request), "direct", "{local}");
    }
    for octets in [[127, 9, 9, 9], [169, 254, 1, 1]] {
        let url = format!("ws://{}", std::net::Ipv4Addr::from(octets));
        assert_eq!(used(&rules, &url, Use::Live), "direct", "{url}");
    }
    assert_eq!(
        used(&rules, "wss://localhost.evil.test", Use::Live),
        "proxy.test:1"
    );
}

#[test]
fn exceptions_cover_names_networks_and_ports() {
    let rules = env_of(&[
        ("HTTPS_PROXY", "proxy.test:1"),
        (
            "NO_PROXY",
            "corp.test, .dotted.test,192.0.2.0/24,only.test:8443,*.star.test,[2001:db8::]/32",
        ),
    ]);
    for (url, direct) in [
        ("wss://corp.test", true),
        ("wss://a.corp.test", true),
        ("wss://notcorp.test", false),
        ("wss://a.dotted.test", true),
        ("wss://192.0.2.7", true),
        ("wss://198.51.100.7", false),
        ("wss://only.test:8443", true),
        ("wss://only.test", false),
        ("wss://x.star.test", true),
        ("wss://[2001:db8::5]", true),
    ] {
        assert_eq!(used(&rules, url, Use::Live) == "direct", direct, "{url}");
    }
    assert_eq!(
        used(
            &env_of(&[("ALL_PROXY", "p.test"), ("NO_PROXY", "*")]),
            "wss://a.test",
            Use::Live
        ),
        "direct"
    );
}

#[test]
fn the_system_setting_keeps_its_own_exceptions() {
    let system = SystemProxy {
        https: Proxy::parse("system.test:3", ProxyKind::Http),
        bypass: ["*.local", "169.254/16", "192.0.2.*", "exact.test"]
            .map(str::to_owned)
            .to_vec(),
        bypass_simple: true,
        ..SystemProxy::default()
    };
    let rules = Rules::from_system(system, &env_of(&[("NO_PROXY", "mine.test")]));
    for (url, direct) in [
        ("wss://box.local", true),
        ("wss://192.0.2.3", true),
        ("wss://hermesbox", true),
        ("wss://exact.test", true),
        ("wss://a.exact.test", false),
        ("wss://a.mine.test", true),
        ("wss://hermes.test", false),
    ] {
        assert_eq!(used(&rules, url, Use::Live) == "direct", direct, "{url}");
    }
}

#[test]
fn a_login_is_read_from_the_address_and_never_printed() {
    let proxy = Proxy::parse("http://sam:p%40ss+w%26rd@proxy.test:80", ProxyKind::Http).unwrap();
    assert_eq!(proxy.login, Some(("sam".into(), "p@ss+w&rd".into())));
    assert_eq!(proxy.port, 80);
    let shown = format!("{proxy:?}");
    assert!(!shown.contains("sam") && !shown.contains("ss+w"), "{shown}");
}

fn runtime() -> tokio::runtime::Runtime {
    let mut builder = tokio::runtime::Builder::new_current_thread();
    builder.enable_all().build().unwrap()
}

async fn read_head(io: &mut TcpStream) -> String {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(io.read_u8().await.unwrap());
    }
    String::from_utf8(head).unwrap()
}

/// A proxy for one connection: gives `answer`, then sends back what it gets.
async fn proxy_once(answer: &'static str) -> (String, tokio::task::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap().to_string();
    let task = tokio::spawn(async move {
        let (mut io, _) = listener.accept().await.unwrap();
        let head = read_head(&mut io).await;
        io.write_all(answer.as_bytes()).await.unwrap();
        let mut byte = [0; 1];
        while io.read_exact(&mut byte).await.is_ok() {
            io.write_all(&byte).await.unwrap();
        }
        head
    });
    (at, task)
}

const GATEWAY: &str = "wss://hermes.example.test/api/ws";
const SOON: Duration = Duration::from_millis(200);
const LATER: Duration = Duration::from_secs(20);

async fn reason(rules: &Rules, limit: Duration) -> &'static str {
    match connect_by(rules, &Url::parse(GATEWAY).unwrap(), limit).await {
        Err(DialError::Proxy(reason)) => reason,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_tunnel_is_opened_with_the_login_and_passes_bytes_on() {
    runtime().block_on(async {
        // The first byte after the head is the gateway's and must not get lost.
        let (at, task) = proxy_once("HTTP/1.1 200 OK\r\nVia: test\r\n\r\n!").await;
        let rules = env_of(&[("HTTPS_PROXY", &format!("http://sam:secret@{at}"))]);
        let url = Url::parse(GATEWAY).unwrap();
        let mut io = connect_by(&rules, &url, LATER).await.unwrap();
        io.write_all(b"hello").await.unwrap();
        let mut back = [0; 6];
        io.read_exact(&mut back).await.unwrap();
        assert_eq!(&back, b"!hello");
        drop(io);
        let head = task.await.unwrap();
        assert!(head.starts_with(
            "CONNECT hermes.example.test:443 HTTP/1.1\r\nHost: hermes.example.test:443\r\n"
        ));
        // base64 of sam:secret
        assert!(
            head.contains("\r\nProxy-Authorization: Basic c2FtOnNlY3JldA==\r\n"),
            "{head}"
        );
    });
}

#[test]
fn each_refusal_of_a_proxy_has_its_own_message() {
    runtime().block_on(async {
        for (login, answer, wanted, again) in [
            ("sam:bad@", "HTTP/1.1 407 No\r\nProxy-Authenticate: Basic realm=\"x\"\r\n\r\n", "refused the sign-in", false),
            ("", "HTTP/1.1 407 No\r\nProxy-Authenticate: Basic realm=\"x\"\r\n\r\n", "asks for a user name", false),
            ("", "HTTP/1.1 407 No\r\nProxy-Authenticate: NTLM\r\nProxy-Authenticate: Negotiate\r\n\r\n", "Windows sign-in", false),
            ("", "HTTP/1.1 403 No\r\n\r\n", "does not allow", false),
            ("", "HTTP/1.1 502 No\r\n\r\n", "cannot reach the gateway", true),
            ("", "SSH-2.0-nonsense\r\n\r\n", "does not understand", true),
        ] {
            let (at, _task) = proxy_once(answer).await;
            let rules = env_of(&[("HTTPS_PROXY", &format!("http://{login}{at}"))]);
            let got = reason(&rules, LATER).await;
            assert!(got.contains(wanted), "{answer:?}: {got}");
            assert!(MESSAGES.contains(&got));
            assert_eq!(crate::transport::retryable_disconnect(got), again, "{got}");
        }
    });
}

#[test]
fn a_proxy_that_hangs_or_is_gone_is_named() {
    runtime().block_on(async {
        let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = silent.local_addr().unwrap().to_string();
        let rules = env_of(&[("HTTPS_PROXY", &at)]);
        assert_eq!(
            reason(&rules, SOON).await,
            "The proxy did not answer in time."
        );
        drop(silent);
        assert!(
            reason(&rules, LATER)
                .await
                .starts_with("Cannot reach the proxy.")
        );
        let tls = env_of(&[("HTTPS_PROXY", "https://proxy.example.test")]);
        assert!(reason(&tls, LATER).await.contains("https://"));
    });
}

#[test]
fn a_script_is_named_only_when_the_direct_way_fails() {
    runtime().block_on(async {
        let gone = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("ws://{}", gone.local_addr().unwrap())).unwrap();
        let system = SystemProxy {
            script: true,
            ..SystemProxy::default()
        };
        let rules = Rules::from_system(system, &Rules::default());
        assert!(connect_by(&rules, &url, LATER).await.is_ok());
        drop(gone);
        match connect_by(&rules, &url, LATER).await {
            Err(DialError::Proxy(reason)) => assert!(reason.contains("automatic script")),
            other => panic!("{other:?}"),
        }
        match connect_by(&Rules::default(), &url, LATER).await {
            Err(DialError::Direct(e)) => {
                assert_eq!(e.kind(), std::io::ErrorKind::ConnectionRefused)
            }
            other => panic!("{other:?}"),
        }
    });
}

#[test]
fn socks5_signs_in_and_names_the_gateway() {
    runtime().block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap().to_string();
        let task = tokio::spawn(async move {
            for verdict in [0, 1] {
                let (mut io, _) = listener.accept().await.unwrap();
                let mut hello = [0; 4];
                io.read_exact(&mut hello).await.unwrap();
                assert_eq!(hello, [5, 2, 0, 2]);
                io.write_all(&[5, 2]).await.unwrap();
                let mut login = [0; 9];
                io.read_exact(&mut login).await.unwrap();
                assert_eq!(&login, b"\x01\x03sam\x03pwd");
                io.write_all(&[1, verdict]).await.unwrap();
                if verdict == 0 {
                    let mut ask = vec![0; 5 + "hermes.example.test".len() + 2];
                    io.read_exact(&mut ask).await.unwrap();
                    assert_eq!(&ask[..5], [5, 1, 0, 3, 19]);
                    assert_eq!(&ask[5..], b"hermes.example.test\x01\xbb");
                    io.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0, b'!'])
                        .await
                        .unwrap();
                }
            }
        });
        let rules = env_of(&[("ALL_PROXY", &format!("socks5://sam:pwd@{at}"))]);
        let url = Url::parse(GATEWAY).unwrap();
        let mut io = connect_by(&rules, &url, LATER).await.unwrap();
        assert_eq!(io.read_u8().await.unwrap(), b'!');
        assert!(reason(&rules, LATER).await.contains("refused the sign-in"));
        task.await.unwrap();
    });
}

static HITS: AtomicUsize = AtomicUsize::new(0);

#[test]
fn plain_requests_send_the_login_through_the_same_rules() {
    runtime().block_on(async {
        let (at, task) =
            proxy_once("HTTP/1.1 502 No\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
        let rules = env_of(&[("HTTPS_PROXY", &format!("http://sam:p%40ss@{at}"))]);
        let client = reqwest::Client::builder()
            .proxy(reqwest::Proxy::custom(move |url| {
                HITS.fetch_add(1, Ordering::Relaxed);
                rules.proxy_for(url, Use::Request)?.to_url()
            }))
            .build()
            .unwrap();
        assert!(
            client
                .get("https://hermes.example.test/api/status")
                .send()
                .await
                .is_err()
        );
        assert!(HITS.load(Ordering::Relaxed) > 0);
        drop(client);
        let head = task.await.unwrap();
        assert!(
            head.starts_with("CONNECT hermes.example.test:443 "),
            "{head}"
        );
        // base64 of sam:p@ss
        assert!(
            head.to_lowercase()
                .contains("proxy-authorization: basic c2ftonbac3m="),
            "{head}"
        );
    });
}
