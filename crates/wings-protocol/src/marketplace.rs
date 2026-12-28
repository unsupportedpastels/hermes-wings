//! SSRF-hardened outbound HTTPS client and safe `.vsix` ZIP extractor for theme
//! marketplace queries and external `https://` image downloads.
//!
//! All outbound HTTP stays strictly inside `wings-protocol` (R2). Production calls
//! enforce `https://` on port 443, public-IP-only DNS pinned via `reqwest::dns::Resolve`,
//! `no_proxy()`, manual redirect re-validation, bounded bodies, MIME + magic-byte checks,
//! zip-slip/symlink/encryption/bomb guards, and [`os_keychain_denied`] isolation.
use crate::credentials::os_keychain_denied;
use crate::http_proxy::{MAX_DOWNLOAD_BODY_BYTES, run_on_pool};
use reqwest::header::{
    ACCEPT, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, LOCATION, USER_AGENT,
};
use reqwest::{Client, Method, Response, dns};
use serde_json::{Map, Value, json};
use std::error::Error as StdError;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::{fmt, sync::Arc, sync::OnceLock, time::Duration};
use url::{Host, Url};

#[path = "app_logo.rs"]
pub mod app_logo;
#[path = "marketplace_favicon.rs"]
mod favicon;
#[path = "marketplace_link_title.rs"]
mod link_title;
pub use link_title::fetch_link_title_async;
#[path = "marketplace_zip.rs"]
mod zip;
pub use favicon::resolve_favicon_async;
pub use zip::ZipArchive;
#[cfg(test)]
use zip::{
    ZIP_CD_SIG, ZIP_EOCD_SIG, ZIP_LOCAL_SIG, ZIP_METHOD_DEFLATE, ZIP_METHOD_STORE, crc32,
    inflate_raw, rfc1951_extra,
};
pub const MARKETPLACE_GALLERY_URL: &str =
    "https://marketplace.visualstudio.com/_apis/public/gallery/extensionquery";
pub const MARKETPLACE_VSIX_ASSET_TYPE: &str = "Microsoft.VisualStudio.Services.VSIXPackage";
pub const MAX_GALLERY_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_VSIX_BYTES: usize = 40 * 1024 * 1024;
pub const MAX_IMAGE_BYTES: usize = MAX_DOWNLOAD_BODY_BYTES;
pub const MAX_ENTRY_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_TOTAL_EXTRACT_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_THEMES: usize = 64;
pub const MAX_REDIRECTS: usize = 5;
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// End-to-end deadline covering resolve POST, VSIX GET, and theme extraction.
pub const FETCH_THEMES_TIMEOUT: Duration = Duration::from_secs(40);
const GALLERY_ACCEPT: &str = "application/json;api-version=3.0-preview.1";
const BAD_MIME: &str = "Unsupported image Content-Type.";
type E = MarketplaceError;
type Res<T> = Result<T, E>;
type BoxErr = Box<dyn StdError + Send + Sync>;
type ValidateFn = fn(&str) -> Res<Url>;
fn ok<T>(cond: bool, err: T) -> Result<(), T> {
    cond.then_some(()).ok_or(err)
}
/// Redacted error returned by marketplace and external image helpers (never logs URLs or IPs).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MarketplaceError {
    Disabled,
    InvalidUrl(&'static str),
    DisallowedHost,
    TooManyRedirects,
    RedirectBlocked(&'static str),
    HttpStatus(u16),
    TooLarge(&'static str),
    Timeout,
    Transport(&'static str),
    InvalidResponse(&'static str),
    InvalidImage(&'static str),
    InvalidArchive(&'static str),
    Message(String),
}
impl MarketplaceError {
    /// Static message safe for synchronous validation paths.
    pub const fn static_message(&self) -> &'static str {
        match self {
            Self::Disabled => "External network access is disabled in isolated mode.",
            Self::InvalidUrl(m) | Self::RedirectBlocked(m) | Self::TooLarge(m) => m,
            Self::Transport(m) | Self::InvalidResponse(m) | Self::InvalidImage(m) => m,
            Self::InvalidArchive(m) => m,
            Self::DisallowedHost => "Target host is disallowed by SSRF policy.",
            Self::TooManyRedirects => "Too many redirects.",
            Self::HttpStatus(_) => "Remote server returned an HTTP error.",
            Self::Timeout => "Request timed out.",
            Self::Message(_) => "Marketplace request failed.",
        }
    }
}
impl fmt::Display for MarketplaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HttpStatus(c) => write!(f, "Remote server returned HTTP {c}."),
            Self::Message(m) => f.write_str(m),
            other => f.write_str(other.static_message()),
        }
    }
}
impl StdError for MarketplaceError {}
/// Supported raster image formats accepted from external `https://` URLs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageKind {
    Png,
    Jpeg,
    Webp,
    Gif,
    Bmp,
}
impl ImageKind {
    pub const fn ext(self) -> &'static str {
        ["png", "jpg", "webp", "gif", "bmp"][self as usize]
    }
    pub fn from_mime(raw: &str) -> Option<Self> {
        match raw.split(';').next()?.trim().to_ascii_lowercase().as_str() {
            "image/png" => Some(Self::Png),
            "image/jpeg" | "image/jpg" => Some(Self::Jpeg),
            "image/webp" => Some(Self::Webp),
            "image/gif" => Some(Self::Gif),
            "image/bmp" | "image/x-ms-bmp" => Some(Self::Bmp),
            _ => None,
        }
    }
    pub fn sniff(b: &[u8]) -> Option<Self> {
        if b.starts_with(b"\x89PNG\r\n\x1a\n") {
            Some(Self::Png)
        } else if b.starts_with(&[0xff, 0xd8, 0xff]) {
            Some(Self::Jpeg)
        } else if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
            Some(Self::Gif)
        } else if b.len() >= 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP" {
            Some(Self::Webp)
        } else if b.len() >= 14 && b.starts_with(b"BM") {
            Some(Self::Bmp)
        } else {
            None
        }
    }
}
/// Validated external image payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchedImage {
    pub kind: ImageKind,
    pub bytes: Vec<u8>,
}
/// Validates an optional `Content-Type` header and raw image magic bytes together.
pub fn validate_image_payload(content_type: Option<&str>, bytes: &[u8]) -> Res<ImageKind> {
    let bad = E::InvalidImage;
    ok(!bytes.is_empty(), bad("Remote image is empty."))?;
    let decl = content_type
        .map(|ct| ImageKind::from_mime(ct).ok_or(bad(BAD_MIME)))
        .transpose()?;
    let det = ImageKind::sniff(bytes).ok_or(bad("Unsupported image format."))?;
    ok(decl.is_none_or(|w| w == det), bad("MIME mismatch."))?;
    Ok(det)
}
/// Returns `true` only for globally routable unicast IPv4 addresses.
pub fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    let net = (a == 100 && (b & 0xc0) == 64)
        || (a == 192 && ((b == 0 && c == 0) || (b == 88 && c == 99)))
        || (a == 198 && (b & 0xfe) == 18);
    let std = ip.is_loopback() || ip.is_private() || ip.is_link_local();
    let ext = ip.is_documentation() || ip.is_multicast() || ip.is_broadcast();
    !(a == 0 || a >= 240 || net || std || ext)
}
/// Returns `true` only for globally routable unicast IPv6 addresses.
pub fn is_public_ipv6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    let rsv = (s[0] == 0x2001 && (s[1] < 0x0200 || s[1] == 0x0db8))
        || s[0] == 0x2002
        || (s[0] == 0x3fff && s[1] < 0x1000);
    (s[0] & 0xe000) == 0x2000 && !rsv
}
/// Returns `true` only for globally routable unicast IP addresses.
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => is_public_ipv4(v),
        IpAddr::V6(v) => is_public_ipv6(v),
    }
}
/// Returns `true` for loopback, local, single-label, invalid, or metadata hostnames.
pub fn is_blocked_hostname(host: &str) -> bool {
    let d = host.trim_end_matches('.');
    if d.is_empty() || d.len() > 253 {
        return true;
    }
    let lo = d.to_ascii_lowercase();
    if let Ok(ip) = lo.parse::<IpAddr>() {
        return !is_public_ip(ip);
    }
    if !lo.contains('.') || lo.split('.').any(str::is_empty) {
        return true;
    }
    let ex = "localhost|ip6-localhost|ip6-loopback|metadata|metadata.google.internal|metadata.goog";
    let sf = ".localhost|.local|.localdomain|.internal|.home.arpa|.lan|.invalid";
    ex.split('|').any(|x| lo == x) || sf.split('|').any(|s| lo.ends_with(s))
}
/// Validates and normalizes an external public `https://` URL (default port 443 only).
pub fn validate_public_https_url(raw: &str) -> Res<Url> {
    let (t, u) = (raw.trim(), |c, m| ok(c, E::InvalidUrl(m)));
    u(!t.is_empty() && t.len() <= 4096, "URL missing or too long.")?;
    let ws = t.bytes().any(|b| b.is_ascii_whitespace());
    let ok_ch = !t.contains('\\') && !has_ctrl(t) && !ws;
    u(ok_ch, "URL has disallowed characters.")?;
    let at = t
        .split_once("://")
        .is_some_and(|(_, r)| r[..r.find(['/', '?', '#']).unwrap_or(r.len())].contains('@'));
    u(!at, "URL credentials are disallowed.")?;
    let mut url = Url::parse(t).map_err(|_| E::InvalidUrl("Invalid HTTPS URL."))?;
    u(url.scheme() == "https", "Only https:// URLs are allowed.")?;
    let bad_a = url.cannot_be_a_base() || !url.username().is_empty() || url.password().is_some();
    u(!bad_a, "Unsupported or disallowed image URL.")?;
    let p_ok = matches!(url.port(), None | Some(443));
    u(p_ok, "Only port 443 is allowed.")?;
    match url.host() {
        Some(Host::Ipv4(ip)) if is_public_ipv4(ip) => {}
        Some(Host::Ipv6(ip)) if is_public_ipv6(ip) => {}
        Some(Host::Domain(d)) if !is_blocked_hostname(d) => {}
        Some(_) => return Err(E::DisallowedHost),
        None => return Err(E::InvalidUrl("URL must include a host.")),
    }
    url.set_fragment(None);
    Ok(url)
}
#[derive(Debug)]
struct BlockedAddrErr;
impl fmt::Display for BlockedAddrErr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("blocked address")
    }
}
impl StdError for BlockedAddrErr {}
fn filter_resolved_addrs(addrs: Vec<SocketAddr>) -> Res<Vec<SocketAddr>> {
    ok(!addrs.is_empty(), E::Transport("Host lookup failed."))?;
    let pub_all = addrs.iter().all(|a| is_public_ip(a.ip()));
    ok(pub_all, E::DisallowedHost)?;
    Ok(addrs)
}
struct GuardedResolver;
impl dns::Resolve for GuardedResolver {
    fn resolve(&self, name: dns::Name) -> dns::Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let blk = || -> BoxErr { Box::new(BlockedAddrErr) };
            ok(!is_blocked_hostname(&host), blk())?;
            let raw: Vec<_> = tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            let addrs = filter_resolved_addrs(raw).map_err(|e| match e {
                E::DisallowedHost => blk(),
                o => Box::new(o) as BoxErr,
            })?;
            Ok(Box::new(addrs.into_iter()) as dns::Addrs)
        })
    }
}
static PUBLIC_CLIENT: OnceLock<Option<Client>> = OnceLock::new();
fn public_client() -> Res<&'static Client> {
    let init = || {
        let mut b = Client::builder().https_only(true).no_proxy();
        b = b
            .pool_max_idle_per_host(0)
            .redirect(reqwest::redirect::Policy::none());
        b = b.connect_timeout(CONNECT_TIMEOUT).timeout(REQUEST_TIMEOUT);
        b.dns_resolver(Arc::new(GuardedResolver)).build().ok()
    };
    let slot = PUBLIC_CLIENT.get_or_init(init).as_ref();
    slot.ok_or(E::Transport("HTTPS client init failed."))
}
fn map_req_err(err: &reqwest::Error) -> E {
    let blocked =
        std::iter::successors(err.source(), |&s| s.source()).any(|s| s.is::<BlockedAddrErr>());
    if blocked {
        E::DisallowedHost
    } else if err.is_timeout() {
        E::Timeout
    } else {
        E::Transport("Remote HTTPS request failed.")
    }
}
fn single_hdr(h: &HeaderMap, name: HeaderName, e: E) -> Res<Option<&str>> {
    let mut it = h.get_all(name).iter();
    let Some(first) = it.next() else {
        return Ok(None);
    };
    ok(it.next().is_none(), e.clone())?;
    first.to_str().map(Some).map_err(|_| e)
}
async fn read_bounded(resp: &mut Response, max: usize) -> Res<Vec<u8>> {
    let big = E::TooLarge("Response exceeded the size limit.");
    let cl = resp.content_length();
    ok(cl.is_none_or(|n| n <= max as u64), big.clone())?;
    let hint = cl.and_then(|n| usize::try_from(n).ok()).unwrap_or(0);
    let mut out = Vec::with_capacity(hint.min(max).min(65_536));
    while let Some(ch) = resp.chunk().await.map_err(|e| map_req_err(&e))? {
        ok(ch.len() <= max - out.len(), big.clone())?;
        out.extend_from_slice(&ch);
    }
    Ok(out)
}
type OptStr = Option<&'static str>;
/// `(method, url, accept, json_body, max_bytes, require_image_mime)`.
struct FetchSpec(Method, Url, OptStr, Option<Vec<u8>>, usize, bool);
fn next_redirect(cur: &Url, hdrs: &HeaderMap, validate: ValidateFn) -> Res<Url> {
    let rb = E::RedirectBlocked;
    let loc = single_hdr(hdrs, LOCATION, rb("Invalid redirect."))?
        .map(str::trim)
        .filter(|s| !s.is_empty() && !has_ctrl(s))
        .ok_or(rb("Redirect missing Location header."))?;
    let joined = cur.join(loc).map_err(|_| rb("Bad redirect URL."))?;
    validate(joined.as_str())
}
async fn fetch_with_policy(
    client: &Client,
    spec: FetchSpec,
    validate: ValidateFn,
    deadline: Duration,
) -> Res<(Option<String>, Vec<u8>)> {
    let fut = async move {
        let FetchSpec(mut m, mut url, mut acc, mut body, max, req_img) = spec;
        let ua = HeaderValue::from_static("Hermes-Desktop");
        for hop in 0..=MAX_REDIRECTS {
            let mut req = client.request(m.clone(), url.clone());
            req = req.header(USER_AGENT, ua.clone());
            if let Some(a) = acc {
                req = req.header(ACCEPT, HeaderValue::from_static(a));
            }
            if let Some(ref b) = body {
                req = req.header(CONTENT_TYPE, HeaderValue::from_static("application/json"));
                req = req.body(b.clone());
            }
            let mut resp = req.send().await.map_err(|e| map_req_err(&e))?;
            let st = resp.status().as_u16();
            if matches!(st, 301 | 302 | 303 | 307 | 308) {
                ok(hop < MAX_REDIRECTS, E::TooManyRedirects)?;
                url = next_redirect(&url, resp.headers(), validate)?;
                if matches!(st, 301..=303) {
                    (m, acc, body) = (Method::GET, None, None);
                }
                continue;
            }
            ok(!(300..400).contains(&st), E::RedirectBlocked("Bad status."))?;
            ok((200..=299).contains(&st), E::HttpStatus(st))?;
            let rct = single_hdr(resp.headers(), CONTENT_TYPE, E::InvalidImage(BAD_MIME));
            let rct = if req_img {
                let v = rct?;
                let ok_m = v.is_none_or(|s| ImageKind::from_mime(s).is_some());
                ok(ok_m, E::InvalidImage(BAD_MIME))?;
                v.map(str::to_owned)
            } else {
                rct.ok().flatten().map(str::to_owned)
            };
            return Ok((rct, read_bounded(&mut resp, max).await?));
        }
        Err(E::TooManyRedirects)
    };
    let res = tokio::time::timeout(deadline, fut).await;
    res.map_err(|_| E::Timeout)?
}
async fn run_pub(spec: FetchSpec) -> Res<(Option<String>, Vec<u8>)> {
    run_pub_with(spec, validate_public_https_url).await
}
async fn run_pub_with(spec: FetchSpec, validate: ValidateFn) -> Res<(Option<String>, Vec<u8>)> {
    let c = public_client()?;
    let fut = fetch_with_policy(c, spec, validate, REQUEST_TIMEOUT);
    run_on_pool(fut)
        .await
        .map_err(|_| E::Transport("HTTP runtime unavailable."))?
}
async fn post_gallery(payload: &Value) -> Res<Value> {
    let u = validate_public_https_url(MARKETPLACE_GALLERY_URL)?;
    let b = serde_json::to_vec(payload).map_err(|_| E::InvalidResponse("Encode failed."))?;
    let (_, raw) = run_pub(FetchSpec(
        Method::POST,
        u,
        Some(GALLERY_ACCEPT),
        Some(b),
        MAX_GALLERY_BYTES,
        false,
    ))
    .await?;
    serde_json::from_slice(&raw).map_err(|_| E::InvalidResponse("Invalid marketplace JSON."))
}
/// Downloads and validates a raster image from a public `https://` URL up to [`MAX_IMAGE_BYTES`].
pub async fn fetch_image_async(raw_url: String) -> Res<FetchedImage> {
    fetch_image_capped_async(raw_url, MAX_IMAGE_BYTES).await
}
/// Downloads and validates a raster image from a public `https://` URL up to `max_bytes`
/// (clamped to [`MAX_IMAGE_BYTES`]). Never attaches gateway credentials or cookies.
pub async fn fetch_image_capped_async(raw_url: String, max_bytes: usize) -> Res<FetchedImage> {
    ok(!os_keychain_denied(), E::Disabled)?;
    let cap = max_bytes.clamp(1, MAX_IMAGE_BYTES);
    let (u, acc) = (
        validate_public_https_url(&raw_url)?,
        Some("image/png,image/jpeg,image/webp,image/gif,image/bmp"),
    );
    let (ct, bytes) = run_pub(FetchSpec(Method::GET, u, acc, None, cap, true)).await?;
    let kind = validate_image_payload(ct.as_deref(), &bytes)?;
    Ok(FetchedImage { kind, bytes })
}
/// Searches the public extension marketplace for color themes.
pub async fn search_marketplace_async(query: String, limit: usize) -> Res<Vec<Value>> {
    ok(!os_keychain_denied(), E::Disabled)?;
    let raw = post_gallery(&build_marketplace_search_body(&query, limit)).await?;
    Ok(parse_marketplace_search_response(&raw, limit))
}
async fn fetch_themes_with(
    client: &Client,
    gallery: Url,
    id: String,
    validate: ValidateFn,
    total: Duration,
    per_req: Duration,
) -> Res<Value> {
    let deadline = tokio::time::Instant::now() + total;
    let rem = || {
        deadline
            .checked_duration_since(tokio::time::Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or(E::Timeout)
    };
    let body = serde_json::to_vec(&build_marketplace_resolve_body(&id))
        .map_err(|_| E::InvalidResponse("Encode failed."))?;
    let resolve_spec = FetchSpec(
        Method::POST,
        gallery,
        Some(GALLERY_ACCEPT),
        Some(body),
        MAX_GALLERY_BYTES,
        false,
    );
    let (_, raw) = fetch_with_policy(client, resolve_spec, validate, rem()?.min(per_req)).await?;
    let meta: Value = serde_json::from_slice(&raw)
        .map_err(|_| E::InvalidResponse("Invalid marketplace JSON."))?;
    let (dn, vu) = parse_extension_asset_with(&meta, &id, validate).map_err(E::Message)?;
    let u = validate(&vu)?;
    let vsix_spec = FetchSpec(Method::GET, u, None, None, MAX_VSIX_BYTES, false);
    let (_, vsix) = fetch_with_policy(client, vsix_spec, validate, rem()?.min(per_req)).await?;
    let dn_bg = dn.clone();
    let themes = tokio::time::timeout(
        rem()?,
        tokio::task::spawn_blocking(move || extract_themes_from_vsix(&vsix, &dn_bg)),
    )
    .await
    .map_err(|_| E::Timeout)?
    .map_err(|_| E::Transport("Theme extraction worker exited."))??;
    Ok(json!({ "extensionId": id, "displayName": dn, "themes": themes }))
}
/// Resolves, downloads, and extracts contributed color themes for `publisher.extension`.
pub async fn fetch_marketplace_themes_async(raw_id: String) -> Res<Value> {
    ok(!os_keychain_denied(), E::Disabled)?;
    let msg = "Expected a Marketplace id like \"publisher.extension\".";
    let id = validate_marketplace_id(&raw_id)
        .ok_or(E::InvalidResponse(msg))?
        .to_owned();
    let gallery = validate_public_https_url(MARKETPLACE_GALLERY_URL)?;
    let client = public_client()?;
    run_on_pool(async move {
        fetch_themes_with(
            client,
            gallery,
            id,
            validate_public_https_url,
            FETCH_THEMES_TIMEOUT,
            REQUEST_TIMEOUT,
        )
        .await
    })
    .await
    .map_err(|_| E::Transport("HTTP runtime unavailable."))?
}
fn opt_str<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k)?.as_str().map(str::trim).filter(|s| !s.is_empty())
}
fn has_ctrl(s: &str) -> bool {
    s.bytes().any(|b| b < 0x20 || b == 0x7f) || s.chars().any(char::is_control)
}
/// Validates a `publisher.extension` marketplace identifier.
pub fn validate_marketplace_id(raw: &str) -> Option<&str> {
    let (t, (p, e)) = (raw.trim(), raw.trim().split_once('.')?);
    let ch = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-');
    let seg = |s: &str| !s.is_empty() && s.bytes().all(ch);
    (t.len() <= 200 && seg(p) && seg(e)).then_some(t)
}
/// Builds the gallery `ExtensionQuery` JSON body for `themes.searchMarketplace`.
pub fn build_marketplace_search_body(query: &str, limit: usize) -> Value {
    let ps = (limit.clamp(1, 50) * 2).min(50);
    let mut crit = vec![
        json!({"filterType":8,"value":"Microsoft.VisualStudio.Code"}),
        json!({"filterType":5,"value":"Themes"}),
        json!({"filterType":12,"value":"4096"}),
    ];
    if let Some(q) = Some(query.trim()).filter(|s| !s.is_empty()) {
        crit.push(json!({"filterType":10,"value":q}));
    }
    json!({"filters":[{"criteria":crit,"pageNumber":1,"pageSize":ps,"sortBy":4,"sortOrder":0}],"flags":772})
}
/// Builds the gallery `ExtensionQuery` JSON body resolving one extension's `.vsix`.
pub fn build_marketplace_resolve_body(id: &str) -> Value {
    json!({"filters":[{"criteria":[{"filterType":7,"value":id}],"pageNumber":1,"pageSize":1}],"flags":914})
}
fn looks_like_icon_theme(ext: &Value) -> bool {
    let tag = |s: &str| {
        s.eq_ignore_ascii_case("icon-theme") || s.eq_ignore_ascii_case("product-icon-theme")
    };
    let tags = ext["tags"].as_array();
    if tags.is_some_and(|t| t.iter().filter_map(Value::as_str).any(tag)) {
        return true;
    }
    let (dn, sd) = (
        ext["displayName"].as_str(),
        ext["shortDescription"].as_str(),
    );
    let hay = format!("{} {}", dn.unwrap_or(""), sd.unwrap_or("")).to_ascii_lowercase();
    let (hb, w) = (hay.as_bytes(), |b: u8| {
        b.is_ascii_alphanumeric() || b == b'_'
    });
    let hit = |n: &str| {
        hay.match_indices(n).any(|(s, _)| {
            (s == 0 || !w(hb[s - 1])) && (s + n.len() == hb.len() || !w(hb[s + n.len()]))
        })
    };
    let keys = "icon theme|file icon|file icons|product icon|product icons|icon pack|fileicons";
    keys.split('|').any(hit)
}
/// Parses a gallery search response into `DesktopMarketplaceSearchItem` JSON objects.
pub fn parse_marketplace_search_response(raw: &Value, limit: usize) -> Vec<Value> {
    let Some(exts) = raw["results"][0]["extensions"].as_array() else {
        return Vec::new();
    };
    exts.iter().filter(|e| !looks_like_icon_theme(e)).filter_map(|e| {
        let (en, po) = (opt_str(e, "extensionName")?, &e["publisher"]);
        let pn = opt_str(po, "publisherName")?;
        let n = e["statistics"].as_array().and_then(|s| s.iter().find_map(|x| (opt_str(x, "statisticName") == Some("install")).then(|| x["value"].as_f64()).flatten()))
            .filter(|v| v.is_finite() && *v >= 0.0).map_or(0, |v| v.round() as u64);
        Some(json!({"extensionId":format!("{pn}.{en}"),"displayName":opt_str(e,"displayName").unwrap_or(en),"publisher":opt_str(po,"displayName").unwrap_or(pn),"description":opt_str(e,"shortDescription").unwrap_or(""),"installs":n}))
    }).take(limit.clamp(1, 50)).collect()
}
/// Parses a single-extension gallery response into `(displayName, https_vsix_url)`.
pub fn parse_marketplace_extension_asset(
    raw: &Value,
    id: &str,
) -> Result<(String, String), String> {
    parse_extension_asset_with(raw, id, validate_public_https_url)
}
fn parse_extension_asset_with(
    raw: &Value,
    id: &str,
    validate: ValidateFn,
) -> Result<(String, String), String> {
    let ext = &raw["results"][0]["extensions"][0];
    let err = |m| format!("Extension \"{id}\" {m}");
    ok(ext.is_object(), err("was not found on the Marketplace."))?;
    let files = ext["versions"][0]["files"].as_array();
    let files = files.ok_or_else(|| err("has no published versions."))?;
    fn pick(f: &Value) -> Option<&str> {
        let ok = opt_str(f, "assetType") == Some(MARKETPLACE_VSIX_ASSET_TYPE);
        ok.then(|| opt_str(f, "source"))?
    }
    let url = files.iter().find_map(pick);
    let url = url.filter(|u| validate(u).is_ok());
    let url = url.ok_or_else(|| format!("Could not find a downloadable package for \"{id}\"."))?;
    let name = opt_str(ext, "displayName").unwrap_or(id).to_owned();
    Ok((name, url.to_owned()))
}
/// Parses `contributes.themes` from `extension/package.json` into `{ label, uiTheme, entryName }`.
pub fn parse_marketplace_theme_manifest(pkg: &Value, fallback: &str) -> Vec<Value> {
    let Some(list) = pkg["contributes"]["themes"].as_array() else {
        return Vec::new();
    };
    let fb = opt_str(pkg, "displayName")
        .or_else(|| opt_str(pkg, "name"))
        .or_else(|| Some(fallback.trim()).filter(|s| !s.is_empty()))
        .unwrap_or("Theme");
    list.iter().filter_map(|e| {
        let p = opt_str(e, "path").filter(|p| !has_ctrl(p) && !p.contains('\\'))?;
        let p = p.strip_prefix("./").unwrap_or(p);
        let p = p.strip_prefix('/').unwrap_or(p);
        (!p.is_empty() && !p.contains("//") && !p.split('/').any(|s| matches!(s, "." | "..")))
            .then(|| json!({"label":opt_str(e,"label").or_else(|| opt_str(e,"id")).unwrap_or(fb),"uiTheme":opt_str(e,"uiTheme"),"entryName":format!("extension/{p}")}))
    }).take(MAX_THEMES).collect()
}
/// Extracts contributed color themes from a `.vsix` ZIP buffer with bounded inflation.
pub fn extract_themes_from_vsix(vsix: &[u8], fallback: &str) -> Res<Vec<Value>> {
    let (arc, z) = (ZipArchive::parse(vsix)?, E::InvalidArchive);
    let pkg_raw = arc.read_entry("extension/package.json", MAX_ENTRY_BYTES)?;
    let pkg_raw = pkg_raw.ok_or(z("Package manifest missing from the extension."))?;
    let pkg: Value = serde_json::from_slice(&pkg_raw).map_err(|_| z("Invalid manifest JSON."))?;
    let mut rem = MAX_TOTAL_EXTRACT_BYTES.saturating_sub(pkg_raw.len());
    let mut out = Vec::new();
    for item in parse_marketplace_theme_manifest(&pkg, fallback) {
        let nm = item["entryName"]
            .as_str()
            .filter(|n| rem > 0 && arc.contains(n));
        let Some(name) = nm else { continue };
        let cap = MAX_ENTRY_BYTES.min(rem);
        let raw = arc.read_entry(name, cap).ok().flatten();
        if let Some(c) = raw.and_then(|b| String::from_utf8(b).ok()) {
            rem -= c.len();
            let mut m = Map::new();
            m.insert("label".into(), item["label"].clone());
            m.insert("contents".into(), Value::String(c));
            if item["uiTheme"].is_string() {
                m.insert("uiTheme".into(), item["uiTheme"].clone());
            }
            out.push(Value::Object(m));
        } else {
            rem -= cap;
        }
    }
    Ok(out)
}
#[cfg(test)]
#[path = "marketplace_tests.rs"]
mod tests;
