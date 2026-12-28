// System-browser OAuth for the desktop public client and native gateway broker.
// A Connection carries only the bearer for that exact gateway. Never persist it,
// attach it to a changed URL or use the Portal bearer as a gateway credential.
use crate::api::Connection;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use rand::{TryRngCore, rngs::OsRng};
use reqwest::blocking::{Client, RequestBuilder, Response};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    io::{ErrorKind, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    thread,
    time::{Duration, Instant},
};
use url::{Url, form_urlencoded};

pub mod cloud;
pub mod machines;

const PORTAL: &str = "https://portal.nousresearch.com";
const CLIENT_ID: &str = "hermes-desktop";
const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

const BROWSER_DENIED: &str = "Browser sign-in is disabled while OS keychain is unavailable.";

pub fn open_system_browser(url: &str, err: &'static str) -> Result<(), String> {
    if crate::credentials::os_keychain_denied() {
        return Err(BROWSER_DENIED.into());
    }
    webbrowser::open(url).map_err(|_| err.into())
}

/// Call on a blocking worker after a user gesture. An empty URL selects Cloud.
/// Use Authorization: Bearer on REST, including POST /api/auth/ws-ticket before
/// each socket dial. No refresh credentials are retained: sign in again on expiry.
pub fn sign_in(gateway_url: &str, nous: bool, stop: &AtomicBool) -> Result<Accounts, String> {
    if crate::credentials::os_keychain_denied() {
        return Err(BROWSER_DENIED.into());
    }
    run_with(gateway_url, PORTAL, nous, stop, |url| {
        open_system_browser(url, "Could not open the system browser for sign-in.")
    })
}

/// A packaged shortcut is an address, never a credential or a request to connect.
/// Only an HTTPS origin can appear on the one-click screen.
pub fn preset_origin(raw: &str) -> Option<String> {
    let base = gateway_base(raw, false)?;
    let uri = Url::parse(&base).ok()?;
    (uri.path() == "/"
        && uri.host_str().is_some()
        && base.len() <= 128
        && !raw.trim().contains('@')
        && !raw.trim().contains('%')
        && !raw
            .trim()
            .split_once("://")?
            .1
            .trim_end_matches('/')
            .contains('/'))
    .then_some(base)
}

/// Normalize an HTTPS gateway base URL for interactive sign-in, stripping
/// trailing slashes while preserving any clean sub-path prefix (e.g. `/hermes`).
pub fn normalize_gateway_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.contains('@')
        || trimmed.contains('%')
        || trimmed.split('/').any(|seg| matches!(seg, "." | ".."))
    {
        return None;
    }
    gateway_base(trimmed, false)
}

#[cfg(unix)]
fn open_nofollow_nonblock() -> i32 {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", _) => 0x0100 | 0x0004,
        ("linux", "aarch64" | "arm" | "powerpc" | "powerpc64") => 0o100000 | 0o4000,
        ("linux", "x86_64" | "x86" | "riscv64" | "loongarch64" | "s390x") => 0o400000 | 0o4000,
        _ => 0,
    }
}

fn read_installed_origin(path: &Path) -> Option<String> {
    let raw = path.to_string_lossy();
    let (name, raw_parent) = (path.file_name()?, path.parent()?);
    let parent = raw_parent.components().as_path();
    if raw.is_empty()
        || raw.contains('\0')
        || raw.ends_with(['/', '\\'])
        || raw.ends_with("/.")
        || raw.ends_with("\\.")
        || !parent.is_absolute()
        || !fs::symlink_metadata(parent).is_ok_and(|m| m.file_type().is_dir())
    {
        return None;
    }
    let dest = parent.join(name);
    let before = fs::symlink_metadata(&dest).ok()?;
    if !before.file_type().is_file() || before.len() > 256 {
        return None;
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(open_nofollow_nonblock());
    }
    let file = opts.open(&dest).ok()?;
    let opened = file.metadata().ok()?;
    if !opened.file_type().is_file() || opened.len() > 256 {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if opened.dev() != before.dev() || opened.ino() != before.ino() {
            return None;
        }
    }
    let mut text = String::new();
    file.take(257).read_to_string(&mut text).ok()?;
    if text.len() > 256 {
        return None;
    }
    preset_origin(&text)
}

pub fn installed_origin() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let bin = exe.parent()?;
    let path = bin.join("resources/gateway.txt");
    #[cfg(target_os = "macos")]
    let path = if bin.ends_with("Contents/MacOS") {
        bin.parent()?.join("Resources/gateway.txt")
    } else {
        path
    };
    read_installed_origin(&path)
}

use std::sync::atomic::{AtomicBool, Ordering};
type Accounts = Vec<(String, Connection)>;
const CANCELED: &str = "Sign-in canceled.";
const DENIED: &str = "Browser sign-in was canceled.";
fn is_cancel(err: &str) -> bool {
    err == CANCELED || err == DENIED
}
fn check_active(stop: &AtomicBool) -> Result<(), String> {
    if stop.load(Ordering::Acquire) {
        Err(CANCELED.into())
    } else {
        Ok(())
    }
}

#[cfg(test)]
fn run(
    gateway: &str,
    portal: &str,
    open: impl FnOnce(&str) -> Result<(), String>,
) -> Result<Accounts, String> {
    run_with(gateway, portal, false, &AtomicBool::new(false), open)
}
fn run_with(
    gateway: &str,
    portal: &str,
    nous: bool,
    stop: &AtomicBool,
    open: impl FnOnce(&str) -> Result<(), String>,
) -> Result<Accounts, String> {
    authorize(
        gateway,
        portal,
        nous,
        stop,
        open,
        |client, base, token, body| {
            if gateway.trim().is_empty() {
                return cloud_connections(client, &base, &token, stop);
            }
            if let Ok(set) = crate::credentials::NativeTokenSet::from_gateway_response(&body) {
                crate::credentials::cache_minted_grant(&base, set);
            }
            Ok(vec![(
                base.clone(),
                Connection {
                    url: base,
                    token,
                    oauth: true,
                    ..Default::default()
                },
            )])
        },
    )
}

// Reuse the exact browser callback, verifier, and exchange for read-only discovery.
// Only the Cloud path can supply a Portal session; a native gateway grant stays local.
fn authorize<T>(
    gateway: &str,
    portal: &str,
    nous: bool,
    stop: &AtomicBool,
    open: impl FnOnce(&str) -> Result<(), String>,
    complete: impl FnOnce(&Client, String, String, Value) -> Result<T, String>,
) -> Result<T, String> {
    check_active(stop)?;
    if nous && gateway.trim().is_empty() {
        return Err("Choose a server to sign in.".into());
    }
    let cloud = gateway.trim().is_empty();
    let base = if cloud {
        portal.to_owned()
    } else {
        gateway_base(gateway, true).ok_or(
            "Enter an HTTPS gateway base URL without credentials, query or fragment. HTTP is only supported on loopback."
        )?
    };
    // A redirect must never replay a code, verifier or exchange body elsewhere.
    // Keep cleartext loopback traffic out of system HTTP proxies as well.
    let mut builder = crate::http_proxy::pin_localhost_loopback_blocking(Client::builder())
        .redirect(reqwest::redirect::Policy::none())
        .timeout(REQUEST_TIMEOUT);
    if base.starts_with("http://") {
        builder = builder.no_proxy();
    }
    let client = builder
        .build()
        .map_err(|_| "Could not initialize HTTPS for sign-in.")?;
    let extra = if cloud {
        Vec::new()
    } else {
        crate::credentials::runtime_headers(&base)
    };
    if !cloud {
        check_gateway(&client, &base, nous, &extra)?;
        check_active(stop)?;
    }

    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .map_err(|_| "Cannot open a loopback port for browser sign-in.")?;
    listener
        .set_nonblocking(true)
        .map_err(|_| "Cannot configure the sign-in listener.")?;
    let host = listener
        .local_addr()
        .map_err(|_| "Cannot determine the sign-in port.")?
        .to_string();
    let redirect = format!("http://{host}/callback");
    let state = random_value()?;
    let verifier = random_value()?;
    let challenge = B64.encode(Sha256::digest(verifier.as_bytes()));
    let mut query = form_urlencoded::Serializer::new(String::new());
    let authorize = if cloud {
        query
            .append_pair("response_type", "code")
            .append_pair("client_id", CLIENT_ID);
        "/oauth/authorize"
    } else {
        if nous {
            query.append_pair("provider", "nous");
        }
        "/auth/native/authorize"
    };
    query
        .append_pair("redirect_uri", &redirect)
        .append_pair("state", &state)
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256");
    if cloud {
        query.append_pair("scope", "agents:read agents:connect");
    }
    // Portal's scope separator is %20, not form encoding's '+'.
    check_active(stop)?;
    open(&format!(
        "{base}{authorize}?{}",
        query.finish().replace('+', "%20")
    ))?;
    let (code, mut tab) = receive_code(
        listener,
        &host,
        &state,
        Instant::now() + LOGIN_TIMEOUT,
        stop,
    )?;
    let result = (|| {
        check_active(stop)?;
        let mut grant = json!({"code": code, "code_verifier": verifier});
        let endpoint = if cloud {
            grant["grant_type"] = json!("authorization_code");
            grant["client_id"] = json!(CLIENT_ID);
            grant["redirect_uri"] = json!(redirect);
            "/api/oauth/token"
        } else {
            "/auth/native/token"
        };
        let response = send(
            with_runtime_headers(
                client.post(format!("{base}{endpoint}")).json(&grant),
                &extra,
                true,
            ),
            "Sign-in code exchange",
        )?;
        let login = crate::credentials::login_id_header(response.headers());
        let mut body = read_json(response, "Sign-in code exchange")?;
        crate::credentials::name_login(&mut body, login);
        let token = checked_token(&body, "Sign-in code exchange")?;
        check_active(stop)?;
        if nous {
            let step = "Confirming your Nous sign-in";
            let identity = read_json(
                send(
                    with_runtime_headers(client.get(format!("{base}/api/auth/me")), &extra, false)
                        .bearer_auth(&token),
                    step,
                )?,
                step,
            )?;
            if identity["provider"] != "nous"
                || identity["user_id"].as_str().is_none_or(str::is_empty)
            {
                return Err(
                    "This server did not confirm your Nous account. Please sign in again.".into(),
                );
            }
            check_active(stop)?;
        }
        complete(&client, base, token, body)
    })();
    let result = check_active(stop).and(result);
    browser_reply(
        &mut tab,
        if result.is_ok() {
            Page::Done
        } else {
            Page::Failed
        },
    );
    result
}

fn gateway_base(raw: &str, allow_loopback_http: bool) -> Option<String> {
    let raw = raw.trim();
    if raw.contains('\\') || raw.chars().any(char::is_control) || !raw.contains("://") {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    let loopback = matches!(url.host_str()?, "127.0.0.1" | "[::1]" | "localhost");
    if !(url.scheme() == "https" || (allow_loopback_http && loopback && url.scheme() == "http"))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    Some(url.as_str().trim_end_matches('/').to_owned())
}

pub(crate) fn with_runtime_headers(
    mut req: RequestBuilder,
    headers: &[(String, String)],
    has_body: bool,
) -> RequestBuilder {
    for (k, v) in headers {
        if crate::http_proxy::is_reserved_runtime_header(k)
            || (has_body && k.eq_ignore_ascii_case("content-type"))
        {
            continue;
        }
        if let (Ok(name), Ok(mut val)) = (
            reqwest::header::HeaderName::from_bytes(k.as_bytes()),
            reqwest::header::HeaderValue::from_str(v),
        ) {
            val.set_sensitive(true);
            req = req.header(name, val);
        }
    }
    req
}

fn check_gateway(
    client: &Client,
    base: &str,
    nous: bool,
    extra: &[(String, String)],
) -> Result<(), String> {
    let get = |path: &str, step: &str| {
        let req = with_runtime_headers(client.get(format!("{base}{path}")), extra, false);
        read_json(send(req, step)?, step)
    };
    let status = get("/api/status", "Gateway status")?;
    if status["auth_required"] == false {
        return Err(
            "This gateway does not require browser sign-in. Use its normal connection method."
                .into(),
        );
    }
    if !status["auth_flows"]
        .as_array()
        .is_some_and(|flows| flows.iter().any(|f| f == "native_pkce"))
    {
        return Err(
            "This gateway does not advertise native_pkce. Cookie-only sign-in is not supported."
                .into(),
        );
    }
    let providers = get("/api/auth/providers", "Gateway sign-in options")?;
    if !providers["providers"].as_array().is_some_and(|list| {
        list.iter()
            .any(|p| p["name"].as_str().is_some_and(|n| !n.is_empty()))
    }) {
        return Err("This gateway has no interactive sign-in provider.".into());
    }
    if nous
        && !providers["providers"].as_array().is_some_and(|list| {
            list.iter()
                .any(|p| p["name"] == "nous" && p["supports_password"] != true)
        })
    {
        return Err(
            "Nous sign-in is not available on this server. Choose Other connections.".into(),
        );
    }
    Ok(())
}

fn cloud_connections(
    client: &Client,
    portal: &str,
    subject: &str,
    stop: &AtomicBool,
) -> Result<Vec<(String, Connection)>, String> {
    check_active(stop)?;
    let step = "Hermes Cloud discovery";
    let body = read_json(
        send(
            client
                .get(format!("{portal}/api/agents"))
                .bearer_auth(subject),
            step,
        )?,
        step,
    )?;
    let agents = body["agents"]
        .as_array()
        .ok_or("Hermes Cloud returned no agent list.")?;
    // Only this fresh Portal snapshot can bind an audience to a destination.
    // Reject ambiguous URLs, even when two rows use different names or IDs.
    let mut counts = HashMap::new();
    let mut candidates = Vec::new();
    for agent in agents {
        let Some(id) = agent["id"].as_str().filter(|id| !id.trim().is_empty()) else {
            continue;
        };
        let Some(url) = agent["dashboardUrl"]
            .as_str()
            .and_then(|s| gateway_base(s, false))
        else {
            continue;
        };
        *counts.entry(url.clone()).or_insert(0usize) += 1;
        let name = agent["name"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(id);
        candidates.push((url, id, name));
    }
    let mut rows = Vec::new();
    let mut failure =
        "No Cloud agents with a unique HTTPS dashboard are available in this team.".to_owned();
    let deadline = Instant::now() + Duration::from_secs(60);
    for (url, id, name) in candidates {
        check_active(stop)?;
        if counts[&url] != 1 {
            continue;
        }
        if Instant::now() >= deadline {
            break;
        }
        let grant = json!({
            "grant_type": "urn:ietf:params:oauth:grant-type:token-exchange",
            "client_id": CLIENT_ID,
            "subject_token": subject,
            "subject_token_type": "urn:ietf:params:oauth:token-type:access_token",
            "audience": format!("agent:{id}")
        });
        let step = "Hermes Cloud agent token exchange";
        let request = client
            .post(format!("{portal}/api/oauth/token"))
            .json(&grant);
        let response = match send(request, step) {
            Ok(r) => r,
            Err(e) => {
                failure = e;
                break;
            }
        };
        // One inaccessible agent must not hide siblings. Stop on session-wide
        // errors (especially rate limiting) and keep only completed exchanges.
        let individual = matches!(response.status().as_u16(), 400 | 403 | 404);
        match access_token(response, step) {
            Ok(token) if token != subject => rows.push((
                name.to_owned(),
                Connection {
                    url,
                    token,
                    oauth: true,
                    ..Default::default()
                },
            )),
            Ok(_) => return Err("Portal did not issue a separate agent bearer.".into()),
            Err(e) => {
                failure = e;
                if !individual {
                    break;
                }
            }
        }
    }
    if rows.is_empty() {
        Err(failure)
    } else {
        Ok(rows)
    }
}

// Do not surface server bodies, redirect locations, callback data or request URLs.
fn send(request: RequestBuilder, step: &str) -> Result<Response, String> {
    request.send().map_err(|err| {
        if err.is_timeout() {
            format!("{step} timed out.")
        } else {
            format!("{step} failed. Check the server address, network and TLS certificate.")
        }
    })
}

fn read_json(response: Response, step: &str) -> Result<Value, String> {
    let status = response.status();
    if !status.is_success() {
        let hint = match status.as_u16() {
            300..=303 | 305..=399 => "Redirect refused. Use the canonical HTTPS address.",
            401 | 403 => "Check access and sign in again.",
            429 => "Rate limited. Try again later.",
            _ => "The server did not complete the request.",
        };
        return Err(format!("{step} (HTTP {}): {hint}", status.as_u16()));
    }
    const MAX: u64 = 1024 * 1024;
    let mut bytes = Vec::new();
    response
        .take(MAX + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| format!("{step}: could not read response."))?;
    if bytes.len() as u64 > MAX {
        return Err(format!("{step}: response too large."));
    }
    serde_json::from_slice(&bytes).map_err(|_| format!("{step}: expected JSON from the server."))
}

fn access_token(response: Response, step: &str) -> Result<String, String> {
    checked_token(&read_json(response, step)?, step)
}

fn checked_token(body: &Value, step: &str) -> Result<String, String> {
    if body
        .get("token_type")
        .is_some_and(|t| !t.as_str().is_some_and(|v| v.eq_ignore_ascii_case("bearer")))
    {
        return Err(format!("{step}: unsupported token type."));
    }
    body["access_token"]
        .as_str()
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_graphic()))
        .map(str::to_owned)
        .ok_or_else(|| format!("{step}: missing or invalid bearer."))
}

fn random_value() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| "Secure randomness unavailable for sign-in.")?;
    Ok(B64.encode(bytes))
}

enum Page {
    Done,
    Cancelled,
    Failed,
    Invalid,
}
fn close_page(heading: &str) -> String {
    // Matches Hermes Desktop native-oauth-login.ts:57-66 verbatim.
    format!(
        r#"<!doctype html><meta charset="utf-8"><title>Hermes</title><body style="font:15px system-ui;margin:3rem;text-align:center"><h2>{heading}</h2><p>You can close this window and return to the app.</p><script>setTimeout(()=>window.close(),800)</script>"#
    )
}
fn browser_reply_parts(page: Page) -> (&'static str, &'static str, String) {
    match page {
        Page::Done => (
            "200 OK",
            "text/html; charset=utf-8",
            close_page("&#10003; Signed in to Hermes"),
        ),
        Page::Cancelled => (
            "200 OK",
            "text/html; charset=utf-8",
            close_page("Sign-in cancelled"),
        ),
        Page::Failed => (
            "200 OK",
            "text/html; charset=utf-8",
            close_page("Sign-in did not complete"),
        ),
        Page::Invalid => (
            "400 Bad Request",
            "text/plain; charset=utf-8",
            "This sign-in link is no longer valid.".to_owned(),
        ),
    }
}

fn browser_reply(socket: &mut TcpStream, page: Page) {
    // The browser learns only the result, never the exchange data or account details.
    let (status, content_type, body) = browser_reply_parts(page);
    let _ = socket.set_write_timeout(Some(Duration::from_secs(1)));
    let _ = write!(
        socket,
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
}

fn receive_code(
    listener: TcpListener,
    host: &str,
    state: &str,
    deadline: Instant,
    stop: &AtomicBool,
) -> Result<(String, TcpStream), String> {
    while Instant::now() < deadline {
        check_active(stop)?;
        let mut socket = match listener.accept() {
            Ok((s, _)) => s,
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(40));
                continue;
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return Err("Cannot accept browser sign-in callback.".into()),
        };
        // Accepted sockets may inherit the listener's nonblocking mode on BSD.
        socket
            .set_nonblocking(false)
            .map_err(|_| "Cannot read browser sign-in callback.")?;
        let result = callback(&mut socket, host, state, deadline);
        match result {
            Some(Ok(code)) => return Ok((code, socket)),
            Some(Err(reason)) => {
                let page = if reason == DENIED {
                    Page::Cancelled
                } else {
                    Page::Failed
                };
                browser_reply(&mut socket, page);
                return Err(reason);
            }
            None => browser_reply(&mut socket, Page::Invalid),
        }
    }
    Err("Browser sign-in timed out. Start sign-in again.".into())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let diff = a
        .iter()
        .zip(b.iter())
        .fold(0u8, |acc, (&x, &y)| acc | (x ^ y));
    std::hint::black_box(diff) == 0
}

// Unrelated requests, including errors without our state, cannot end a login.
fn callback(
    socket: &mut TcpStream,
    host: &str,
    state: &str,
    deadline: Instant,
) -> Option<Result<String, String>> {
    let end = deadline.min(Instant::now() + Duration::from_secs(2));
    let mut buf = [0; 16384];
    let mut n: usize = 0;
    let hdr_end = loop {
        if n == buf.len() {
            return None;
        }
        socket
            .set_read_timeout(Some(end.checked_duration_since(Instant::now())?))
            .ok()?;
        // The header terminator may straddle two reads.
        let start = n.saturating_sub(3);
        let read = match socket.read(&mut buf[n..]) {
            Ok(0) => return None,
            Ok(r) => r,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return None,
        };
        n += read;
        if let Some(pos) = buf[start..n].windows(4).position(|w| w == b"\r\n\r\n") {
            break start + pos + 4;
        }
    };
    let mut lines = std::str::from_utf8(&buf[..hdr_end]).ok()?.split("\r\n");
    let mut request = lines.next()?.split(' ');
    if request.next()? != "GET" {
        return None;
    }
    let query = request.next()?.strip_prefix("/callback?")?;
    if !matches!(request.next()?, "HTTP/1.0" | "HTTP/1.1")
        || request.next().is_some()
        || query.contains('#')
    {
        return None;
    }
    let mut hosts = lines
        .take_while(|line| !line.is_empty())
        .filter_map(|line| line.split_once(':'))
        .filter(|(key, _)| key.eq_ignore_ascii_case("host"));
    if hosts.next()?.1.trim() != host || hosts.next().is_some() {
        return None;
    }
    let mut fields = HashMap::new();
    for (key, value) in form_urlencoded::parse(query.as_bytes()) {
        if !matches!(
            key.as_ref(),
            "state" | "error" | "code" | "error_description"
        ) || fields.insert(key, value).is_some()
        {
            return None;
        }
    }
    if state.is_empty() || !constant_time_eq(fields.get("state")?.as_bytes(), state.as_bytes()) {
        return None;
    }
    Some(match (fields.get("error"), fields.get("code")) {
        (None, Some(code))
            if !fields.contains_key("error_description")
                && !code.is_empty()
                && code.len() <= 4096
                && code.bytes().all(|b| b.is_ascii_graphic()) =>
        {
            Ok(code.to_string())
        }
        (Some(error), None) if error == "access_denied" => Err(DENIED.into()),
        _ => Err("The browser did not return a valid authorization code.".into()),
    })
}

#[cfg(test)]
mod protocol;
#[cfg(test)]
mod quick_tests;
#[cfg(test)]
#[path = "signin_tests.rs"]
mod tests;
