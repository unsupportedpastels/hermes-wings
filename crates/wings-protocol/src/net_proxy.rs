//! Which proxy a connection uses, for plain requests and live connections alike.
//!
//! The environment comes first (`HTTPS_PROXY`, `HTTP_PROXY`, `ALL_PROXY`, `NO_PROXY`), then the
//! setting of the operating system, read by the function given to [`set_system_reader`]. This
//! computer itself is always reached directly.

use std::fmt;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use url::{Host, Url};

#[path = "net_proxy_dial.rs"]
mod dial;
pub(crate) use dial::{DialError, connect};
pub use dial::{MESSAGES, retryable};

/// How long plain requests use one reading of the system setting. Live connections read it anew.
const SYSTEM_MAX_AGE: Duration = Duration::from_secs(30);

/// How to talk to a proxy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProxyKind {
    /// `CONNECT` over plain TCP.
    Http,
    /// `CONNECT` over TLS. Plain requests only.
    Https,
    /// SOCKS version 5; the proxy looks names up.
    Socks5,
}

/// One proxy. Its `Debug` form leaves the login out.
#[derive(Clone, PartialEq, Eq)]
pub struct Proxy {
    kind: ProxyKind,
    host: String,
    port: u16,
    login: Option<(String, String)>,
}

impl fmt::Debug for Proxy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let login = if self.login.is_some() { "***@" } else { "" };
        write!(f, "{:?} {login}{}:{}", self.kind, self.host, self.port)
    }
}

impl Proxy {
    /// Reads `host:port` or `scheme://user:password@host:port`; `kind` applies without a scheme.
    pub fn parse(raw: &str, kind: ProxyKind) -> Option<Self> {
        let raw = raw.trim();
        let (kind, rest) = match raw.split_once("://") {
            None => (kind, raw),
            Some((scheme, rest)) => match scheme.to_ascii_lowercase().as_str() {
                "http" => (ProxyKind::Http, rest),
                "https" => (ProxyKind::Https, rest),
                "socks" | "socks5" | "socks5h" => (ProxyKind::Socks5, rest),
                _ => return None,
            },
        };
        let default_port = match kind {
            ProxyKind::Http => 80,
            ProxyKind::Https => 443,
            ProxyKind::Socks5 => 1080,
        };
        // A scheme without a default port, so that an explicit `:80` or `:443` is kept.
        let url = Url::parse(&format!("proxy://{rest}")).ok()?;
        let host = url.host_str().filter(|h| !h.is_empty())?.to_owned();
        let decode = |s: &str| {
            let query = format!("v={}", s.replace('+', "%2B").replace('&', "%26"));
            url::form_urlencoded::parse(query.as_bytes())
                .next()
                .map(|(_, v)| v.into_owned())
                .unwrap_or_default()
        };
        let login = (!url.username().is_empty() || url.password().is_some())
            .then(|| (decode(url.username()), decode(url.password().unwrap_or(""))));
        Some(Self {
            kind,
            host,
            port: url.port().unwrap_or(default_port),
            login,
        })
    }

    /// The address with its login, for the HTTP client only.
    fn to_url(&self) -> Option<Url> {
        let scheme = match self.kind {
            ProxyKind::Http => "http",
            ProxyKind::Https => "https",
            ProxyKind::Socks5 => "socks5h",
        };
        let mut url = Url::parse(&format!("{scheme}://{}:{}", self.host, self.port)).ok()?;
        if let Some((user, password)) = &self.login {
            url.set_username(user).ok()?;
            url.set_password(Some(password)).ok()?;
        }
        Some(url)
    }
}

/// The proxy setting of the operating system.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SystemProxy {
    pub http: Option<Proxy>,
    pub https: Option<Proxy>,
    pub socks: Option<Proxy>,
    /// Hosts that are reached directly, as the system writes them.
    pub bypass: Vec<String>,
    /// Names without a dot are reached directly.
    pub bypass_simple: bool,
    /// An automatic script or address is set. Wings cannot run it.
    pub script: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Use {
    Request,
    Live,
}

/// The proxies and exceptions in force at one moment.
#[derive(Clone, Debug, Default)]
pub(crate) struct Rules {
    http: Option<Proxy>,
    https: Option<Proxy>,
    all: Option<Proxy>,
    /// The system's SOCKS setting comes first for live connections, as in Chromium.
    socks_first: bool,
    direct: Vec<Exception>,
    script: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Exception {
    Everything,
    Simple,
    Net(IpAddr, u8),
    Name {
        pattern: String,
        port: Option<u16>,
        subdomains: bool,
    },
}

fn network(raw: &str) -> Option<Exception> {
    let (base, bits) = match raw.split_once('/') {
        Some((base, bits)) => (base, Some(bits.parse::<u8>().ok()?)),
        None => (raw, None),
    };
    let bare = base.trim_start_matches('[').trim_end_matches(']');
    let ip = bare.parse::<IpAddr>().ok().or_else(|| {
        // macOS leaves trailing zeros out, as in `169.254/16`.
        bits?;
        let missing = 3usize.checked_sub(bare.matches('.').count())?;
        format!("{bare}{}", ".0".repeat(missing)).parse().ok()
    })?;
    let whole = if ip.is_ipv4() { 32 } else { 128 };
    let bits = bits.unwrap_or(whole);
    (bits <= whole).then_some(Exception::Net(ip, bits))
}

impl Exception {
    /// `subdomains`: a plain name covers what is below it, as in `NO_PROXY`.
    fn parse(raw: &str, subdomains: bool) -> Option<Self> {
        let raw = raw.trim().to_ascii_lowercase();
        match raw.as_str() {
            "" => return None,
            "*" => return Some(Self::Everything),
            "<local>" => return Some(Self::Simple),
            _ => {}
        }
        if let Some(net) = network(&raw) {
            return Some(net);
        }
        let (name, port) = match raw.rsplit_once(':') {
            Some((name, port)) => (name, Some(port.parse().ok()?)),
            None => (raw.as_str(), None),
        };
        if port.is_some()
            && let Some(Self::Net(ip, _)) = network(name)
        {
            return Some(Self::Name {
                pattern: ip.to_string(),
                port,
                subdomains: false,
            });
        }
        let (pattern, dotted) = match name.strip_prefix('.') {
            Some(rest) => (rest, true),
            None => (name, false),
        };
        Some(Self::Name {
            pattern: pattern.trim_end_matches('.').to_owned(),
            port,
            subdomains: subdomains || dotted,
        })
    }

    fn covers(&self, host: &str, ip: Option<IpAddr>, port: u16) -> bool {
        match self {
            Self::Everything => true,
            Self::Simple => ip.is_none() && !host.contains('.'),
            Self::Net(net, bits) => ip.is_some_and(|ip| same_net(*net, ip, *bits)),
            Self::Name {
                pattern,
                port: only,
                subdomains,
            } => {
                let below = || {
                    let head = host.strip_suffix(pattern.as_str());
                    head.is_some_and(|h| h.ends_with('.'))
                };
                only.is_none_or(|p| p == port)
                    && (glob(pattern, host) || (*subdomains && ip.is_none() && below()))
            }
        }
    }
}

fn same_net(net: IpAddr, ip: IpAddr, bits: u8) -> bool {
    let wide = |ip: IpAddr| match ip {
        IpAddr::V4(v4) => (u128::from(v4.to_bits()) << 96, true),
        IpAddr::V6(v6) => (v6.to_bits(), false),
    };
    let ((a, a4), (b, b4)) = (wide(net), wide(ip));
    a4 == b4 && (bits == 0 || (a ^ b) >> (128 - u32::from(bits)) == 0)
}

/// Whether `text` fits `pattern`, in which `*` stands for anything.
fn glob(pattern: &str, text: &str) -> bool {
    let Some((head, rest)) = pattern.split_once('*') else {
        return pattern == text;
    };
    let Some(mut text) = text.strip_prefix(head) else {
        return false;
    };
    let mut parts: Vec<&str> = rest.split('*').collect();
    let tail = parts.pop().unwrap_or_default();
    for part in parts {
        let Some(at) = text.find(part) else {
            return false;
        };
        text = &text[at + part.len()..];
    }
    text.ends_with(tail)
}

/// This computer: never sent to a proxy, whatever the settings say.
fn is_local(host: &str, ip: Option<IpAddr>) -> bool {
    match ip {
        Some(IpAddr::V4(ip)) => ip.is_loopback() || ip.is_link_local(),
        Some(IpAddr::V6(ip)) => {
            ip.is_loopback()
                || ip.is_unicast_link_local()
                || ip.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
        None => host == "localhost" || host.ends_with(".localhost"),
    }
}

impl Rules {
    fn from_env(var: impl Fn(&str) -> Option<String>) -> Self {
        let get = |name: &str| {
            let value = var(name).or_else(|| var(&name.to_ascii_uppercase()));
            value.filter(|v| !v.trim().is_empty())
        };
        let proxy = |name| Proxy::parse(&get(name)?, ProxyKind::Http);
        let skip = get("no_proxy").unwrap_or_default();
        Self {
            http: proxy("http_proxy"),
            https: proxy("https_proxy"),
            all: proxy("all_proxy"),
            socks_first: false,
            direct: skip
                .split(',')
                .filter_map(|raw| Exception::parse(raw, true))
                .collect(),
            script: false,
        }
    }

    fn has_proxy(&self) -> bool {
        self.http.is_some() || self.https.is_some() || self.all.is_some()
    }

    /// The system's proxies, with the exceptions of `env` on top.
    fn from_system(system: SystemProxy, env: &Self) -> Self {
        let mut direct = env.direct.clone();
        direct.extend(
            system
                .bypass
                .iter()
                .filter_map(|b| Exception::parse(b, false)),
        );
        if system.bypass_simple {
            direct.push(Exception::Simple);
        }
        Self {
            http: system.http,
            https: system.https,
            all: system.socks,
            socks_first: true,
            direct,
            script: system.script,
        }
    }

    fn proxy_for(&self, url: &Url, purpose: Use) -> Option<&Proxy> {
        let port = url.port_or_known_default()?;
        let (host, ip) = match url.host()? {
            Host::Domain(name) => (name.trim_end_matches('.').to_ascii_lowercase(), None),
            Host::Ipv4(ip) => (ip.to_string(), Some(IpAddr::V4(ip))),
            Host::Ipv6(ip) => (ip.to_string(), Some(IpAddr::V6(ip))),
        };
        if is_local(&host, ip) || self.direct.iter().any(|e| e.covers(&host, ip, port)) {
            return None;
        }
        let (http, https, all) = (self.http.as_ref(), self.https.as_ref(), self.all.as_ref());
        match purpose {
            Use::Live if self.socks_first => all.or(https).or(http),
            Use::Live => https.or(all).or(http),
            Use::Request if url.scheme() == "http" => http.or(all),
            Use::Request => https.or(all),
        }
    }
}

type Reader = fn() -> SystemProxy;
static READER: OnceLock<Reader> = OnceLock::new();
static SYSTEM: Mutex<Option<(Instant, Arc<Rules>)>> = Mutex::new(None);

/// Says how to read the setting of the operating system. The first call counts.
pub fn set_system_reader(reader: Reader) {
    let _ = READER.set(reader);
}

fn env() -> &'static Arc<Rules> {
    static ENV: OnceLock<Arc<Rules>> = OnceLock::new();
    ENV.get_or_init(|| Arc::new(Rules::from_env(|name| std::env::var(name).ok())))
}

/// The rules now, with a system setting at most `max_age` old. May block for a moment.
fn rules(max_age: Duration) -> Arc<Rules> {
    let Some(read) = READER.get().filter(|_| !env().has_proxy()) else {
        return Arc::clone(env());
    };
    let mut system = SYSTEM.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((at, rules)) = &*system
        && at.elapsed() < max_age
    {
        return Arc::clone(rules);
    }
    let rules = Arc::new(Rules::from_system(read(), env()));
    *system = Some((Instant::now(), Arc::clone(&rules)));
    rules
}

/// The rules for a new live connection: a network change is followed by a new connection.
async fn rules_now() -> Arc<Rules> {
    if READER.get().is_none() || env().has_proxy() {
        return Arc::clone(env());
    }
    let read = tokio::task::spawn_blocking(|| rules(Duration::ZERO));
    read.await.unwrap_or_else(|_| Arc::clone(env()))
}

/// The same rules for the HTTP client.
pub(crate) fn for_requests() -> reqwest::Proxy {
    reqwest::Proxy::custom(|url| {
        let rules = rules(SYSTEM_MAX_AGE);
        rules.proxy_for(url, Use::Request)?.to_url()
    })
}

#[cfg(test)]
#[path = "net_proxy_tests.rs"]
mod tests;
