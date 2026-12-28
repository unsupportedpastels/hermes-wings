//! Opens the TCP connection of a live connection, through a proxy where the rules name one.
//!
//! The proxy only passes bytes on: TLS to the gateway starts inside the tunnel and is checked
//! against the gateway's own name.

use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use base64::Engine;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;
use url::{Host, Url};

use super::{Proxy, ProxyKind, Rules, Use, rules_now};

/// Shorter than the limits of the callers, so that the message names the proxy.
const PROXY_TIMEOUT: Duration = Duration::from_secs(8);
/// A proxy that answers with more than this before the tunnel opens is not one.
const MAX_HEAD: usize = 16 * 1024;

const LOGIN_REFUSED: &str =
    "The proxy refused the sign-in. Check the user name and password in the proxy address.";
const LOGIN_NEEDED: &str =
    "The proxy asks for a user name and password. Add them to the proxy address in HTTPS_PROXY.";
const LOGIN_WINDOWS: &str = "The proxy asks for a Windows sign-in, which Hermes Wings does not support. Use a proxy that accepts a user name and password.";
const DENIED: &str = "The proxy does not allow a connection to this gateway.";
const NO_GATEWAY: &str = "The proxy cannot reach the gateway. Try reconnecting shortly.";
const NO_PROXY: &str = "Cannot reach the proxy. Check the proxy settings of this computer.";
const HUNG: &str = "The proxy did not answer in time.";
const BROKEN: &str = "The proxy gave an answer Hermes Wings does not understand.";
const TLS_PROXY: &str = "Live connections cannot use a proxy whose address starts with https://. Use its http:// address.";
const SCRIPT: &str = "Cannot reach the gateway. This computer finds its proxy with an automatic script, which Hermes Wings does not support. Set HTTPS_PROXY to the address of the proxy.";

/// Every message about a proxy. None holds an address or a login.
pub const MESSAGES: [&str; 10] = [
    LOGIN_REFUSED,
    LOGIN_NEEDED,
    LOGIN_WINDOWS,
    DENIED,
    NO_GATEWAY,
    NO_PROXY,
    HUNG,
    BROKEN,
    TLS_PROXY,
    SCRIPT,
];

/// Whether trying again can help without the person changing anything.
pub fn retryable(reason: &str) -> bool {
    matches!(reason, NO_GATEWAY | NO_PROXY | HUNG | BROKEN | SCRIPT)
}

#[derive(Debug)]
pub(crate) enum DialError {
    /// The gateway itself could not be reached, without a proxy.
    Direct(io::Error),
    /// One of [`MESSAGES`].
    Proxy(&'static str),
}

/// Connects to the host of `url` by the rules in force now.
pub(crate) async fn connect(url: &Url) -> Result<TcpStream, DialError> {
    connect_by(&*rules_now().await, url, PROXY_TIMEOUT).await
}

pub(super) async fn connect_by(
    rules: &Rules,
    url: &Url,
    limit: Duration,
) -> Result<TcpStream, DialError> {
    let missing = || DialError::Direct(io::ErrorKind::InvalidInput.into());
    let port = url.port_or_known_default().ok_or_else(missing)?;
    let host = url.host().ok_or_else(missing)?;
    if let Some(proxy) = rules.proxy_for(url, Use::Live) {
        let tunnel = timeout(limit, tunnel(proxy, &host, port)).await;
        return tunnel.unwrap_or(Err(HUNG)).map_err(DialError::Proxy);
    }
    let io = match host {
        // Do not let the resolver choose another machine for `localhost`.
        Host::Domain("localhost") => {
            let v4 = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
            let v6 = SocketAddr::from((Ipv6Addr::LOCALHOST, port));
            TcpStream::connect(&[v4, v6][..]).await
        }
        Host::Domain(name) => TcpStream::connect((name, port)).await,
        Host::Ipv4(ip) => TcpStream::connect((ip, port)).await,
        Host::Ipv6(ip) => TcpStream::connect((ip, port)).await,
    };
    io.map_err(|e| {
        if rules.script {
            DialError::Proxy(SCRIPT)
        } else {
            DialError::Direct(e)
        }
    })
}

async fn tunnel(proxy: &Proxy, host: &Host<&str>, port: u16) -> Result<TcpStream, &'static str> {
    if proxy.kind == ProxyKind::Https {
        return Err(TLS_PROXY);
    }
    let address = proxy.host.trim_start_matches('[').trim_end_matches(']');
    let mut io = TcpStream::connect((address, proxy.port))
        .await
        .map_err(|_| NO_PROXY)?;
    match proxy.kind {
        ProxyKind::Socks5 => socks5(&mut io, proxy, host, port).await?,
        ProxyKind::Http | ProxyKind::Https => http_connect(&mut io, proxy, host, port).await?,
    }
    Ok(io)
}

async fn http_connect(
    io: &mut TcpStream,
    proxy: &Proxy,
    host: &Host<&str>,
    port: u16,
) -> Result<(), &'static str> {
    let agent = crate::http_proxy::WINGS_USER_AGENT;
    // `Host` writes IPv6 addresses in brackets.
    let mut ask =
        format!("CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\nUser-Agent: {agent}\r\n");
    if let Some((user, password)) = &proxy.login {
        let login = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"));
        ask.push_str(&format!("Proxy-Authorization: Basic {login}\r\n"));
    }
    ask.push_str("\r\n");
    io.write_all(ask.as_bytes()).await.map_err(|_| NO_PROXY)?;
    let mut head = Vec::new();
    // One byte at a time: what follows the head belongs to the gateway.
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() >= MAX_HEAD {
            return Err(BROKEN);
        }
        head.push(io.read_u8().await.map_err(|_| BROKEN)?);
    }
    let head = String::from_utf8_lossy(&head);
    let mut lines = head.lines();
    let mut status = lines.next().unwrap_or_default().split_whitespace();
    if !status.next().is_some_and(|v| v.starts_with("HTTP/1.")) {
        return Err(BROKEN);
    }
    let code = status.next().and_then(|c| c.parse::<u16>().ok());
    match code.ok_or(BROKEN)? {
        200..=299 => Ok(()),
        407 => {
            let ways: Vec<String> = lines
                .filter_map(|l| l.split_once(':'))
                .filter(|(name, _)| name.eq_ignore_ascii_case("proxy-authenticate"))
                .map(|(_, way)| way.trim().to_ascii_lowercase())
                .collect();
            let windows = |w: &String| w.starts_with("negotiate") || w.starts_with("ntlm");
            Err(if !ways.is_empty() && ways.iter().all(windows) {
                LOGIN_WINDOWS
            } else if proxy.login.is_some() {
                LOGIN_REFUSED
            } else {
                LOGIN_NEEDED
            })
        }
        500..=599 => Err(NO_GATEWAY),
        _ => Err(DENIED),
    }
}

async fn socks5(
    io: &mut TcpStream,
    proxy: &Proxy,
    host: &Host<&str>,
    port: u16,
) -> Result<(), &'static str> {
    const NO_LOGIN: u8 = 0;
    const PASSWORD: u8 = 2;
    let hello: &[u8] = match proxy.login {
        Some(_) => &[5, 2, NO_LOGIN, PASSWORD],
        None => &[5, 1, NO_LOGIN],
    };
    io.write_all(hello).await.map_err(|_| NO_PROXY)?;
    let mut chosen = [0; 2];
    io.read_exact(&mut chosen).await.map_err(|_| BROKEN)?;
    match (chosen, &proxy.login) {
        ([5, NO_LOGIN], _) => {}
        ([5, PASSWORD], Some((user, password))) => {
            let mut login = vec![1];
            for part in [user, password] {
                login.push(u8::try_from(part.len()).map_err(|_| LOGIN_REFUSED)?);
                login.extend_from_slice(part.as_bytes());
            }
            io.write_all(&login).await.map_err(|_| NO_PROXY)?;
            let mut verdict = [0; 2];
            io.read_exact(&mut verdict)
                .await
                .map_err(|_| LOGIN_REFUSED)?;
            if verdict[1] != 0 {
                return Err(LOGIN_REFUSED);
            }
        }
        ([5, _], Some(_)) => return Err(LOGIN_REFUSED),
        ([5, _], None) => return Err(LOGIN_NEEDED),
        _ => return Err(BROKEN),
    }
    let mut ask = vec![5, 1, 0];
    match host {
        Host::Domain(name) => {
            ask.push(3);
            ask.push(u8::try_from(name.len()).map_err(|_| DENIED)?);
            ask.extend_from_slice(name.as_bytes());
        }
        Host::Ipv4(ip) => {
            ask.push(1);
            ask.extend_from_slice(&ip.octets());
        }
        Host::Ipv6(ip) => {
            ask.push(4);
            ask.extend_from_slice(&ip.octets());
        }
    }
    ask.extend_from_slice(&port.to_be_bytes());
    io.write_all(&ask).await.map_err(|_| NO_PROXY)?;
    let mut answer = [0; 4];
    io.read_exact(&mut answer).await.map_err(|_| BROKEN)?;
    match answer[..2] {
        [5, 0] => {}
        [5, 2] => return Err(DENIED),
        [5, _] => return Err(NO_GATEWAY),
        _ => return Err(BROKEN),
    }
    // The address the proxy uses is of no interest, but it has to be read.
    let len = match answer[3] {
        1 => 4,
        4 => 16,
        3 => usize::from(io.read_u8().await.map_err(|_| BROKEN)?),
        _ => return Err(BROKEN),
    };
    let mut rest = vec![0; len + 2];
    io.read_exact(&mut rest).await.map_err(|_| BROKEN)?;
    Ok(())
}
