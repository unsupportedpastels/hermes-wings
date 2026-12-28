//! A site's own icon for the connector cards (`electron/favicon.ts`).
//!
//! Reads the page, ranks every icon it or its web app manifest declares, then tries the well-known
//! paths. Only the site itself is asked, never an icon service, so no third party learns which
//! connector is being set up. Every request goes through the public HTTPS client, which refuses
//! private and local addresses on every redirect.

use super::{FetchSpec, run_pub, validate_public_https_url};
use crate::credentials::os_keychain_denied;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use reqwest::Method;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;
use url::Url;

const MAX_PAGE_BYTES: usize = 2 * 1024 * 1024;
const MAX_ICON_BYTES: usize = 512 * 1024;
const MIN_ICON_BYTES: usize = 48;
const MAX_CANDIDATES: usize = 6;
const MAX_CACHED: usize = 256;
const TOTAL_TIME: Duration = Duration::from_secs(25);

const SCORE_SVG: u32 = 1024;
const SCORE_ANY: u32 = 512;
const SCORE_APPLE_TOUCH: u32 = 180;
const SCORE_UNSIZED: u32 = 96;
const SCORE_GUESS: u32 = 48;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Candidate {
    score: u32,
    url: Url,
}

static CACHE: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();

/// The site's icon as a data URL, or `""` when it shows none. Answers are kept until the app
/// closes, so a card that is drawn again asks nobody.
pub async fn resolve_favicon_async(raw: String) -> String {
    let Some(page) = validate_public_https_url(&raw)
        .ok()
        .filter(|_| !os_keychain_denied())
    else {
        return String::new();
    };
    let key = page.origin().ascii_serialization() + page.path();
    let cache = CACHE.get_or_init(Mutex::default);
    let known = cache
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&key)
        .cloned();
    if let Some(icon) = known {
        return icon;
    }
    let Ok(icon) = tokio::time::timeout(TOTAL_TIME, resolve(&page)).await else {
        return String::new();
    };
    let mut kept = cache.lock().unwrap_or_else(PoisonError::into_inner);
    if kept.len() >= MAX_CACHED {
        kept.clear();
    }
    kept.insert(key, icon.clone());
    icon
}

async fn get(url: Url, accept: &'static str, max: usize) -> Option<(Option<String>, Vec<u8>)> {
    let spec = FetchSpec(Method::GET, url, Some(accept), None, max, false);
    run_pub(spec).await.ok()
}

async fn resolve(page: &Url) -> String {
    let mut found = Vec::new();
    let accept = "text/html,application/xhtml+xml";
    if let Some((_, body)) = get(page.clone(), accept, MAX_PAGE_BYTES).await {
        let html = String::from_utf8_lossy(&body);
        let (icons, manifest) = declared(&html, page);
        found.extend(icons);
        if let Some(at) = manifest
            && let Some((_, raw)) = get(at.clone(), "application/json", MAX_PAGE_BYTES).await
        {
            found.extend(from_manifest(&raw, &at));
        }
    }
    found.extend(guesses(page));
    for icon in ranked(found) {
        if let Some((kind, bytes)) = get(icon.url, "image/*", MAX_ICON_BYTES).await
            && let Some(mime) = image_mime(kind.as_deref().unwrap_or(""), &bytes)
        {
            return format!("data:{mime};base64,{}", STANDARD.encode(&bytes));
        }
    }
    String::new()
}

/// Every address the page picks is admitted on its own.
fn admitted(href: &str, base: &Url) -> Option<Url> {
    let joined = base.join(href.trim()).ok()?;
    validate_public_https_url(joined.as_str()).ok()
}

fn attr(tag: &str, name: &str) -> String {
    let lower = tag.to_ascii_lowercase();
    for (at, _) in lower.match_indices(name) {
        let starts = lower[..at].ends_with(|c: char| c.is_ascii_whitespace());
        let rest = tag[at + name.len()..].trim_start();
        let Some(value) = rest.strip_prefix('=').filter(|_| starts) else {
            continue;
        };
        let value = value.trim_start();
        let quoted = value
            .strip_prefix('"')
            .and_then(|v| v.split_once('"'))
            .or_else(|| value.strip_prefix('\'').and_then(|v| v.split_once('\'')));
        return quoted.map_or_else(
            || {
                let end = value.find(|c: char| c.is_ascii_whitespace() || c == '>');
                value[..end.unwrap_or(value.len())].to_owned()
            },
            |(inner, _)| inner.to_owned(),
        );
    }
    String::new()
}

fn tags<'a>(html: &'a str, lower: &str, open: &str) -> Vec<&'a str> {
    let ends = |at: usize| lower[at..].find('>').map(|len| at + len + 1);
    lower
        .match_indices(open)
        .filter_map(|(at, _)| html.get(at..ends(at)?))
        .collect()
}

/// `180x180 32x32` is 180; `any` is a scalable or many-size file.
fn largest_size(sizes: &str) -> u32 {
    let edge = |token: &str| {
        if token.eq_ignore_ascii_case("any") {
            return SCORE_ANY;
        }
        let first = token.split(['x', 'X']).next();
        first.and_then(|n| n.parse().ok()).unwrap_or(0)
    };
    sizes.split_ascii_whitespace().map(edge).max().unwrap_or(0)
}

fn score(rel: &str, kind: &str, sizes: &str) -> u32 {
    if kind.contains("svg") || rel.contains("mask-icon") {
        return SCORE_SVG;
    }
    match largest_size(sizes) {
        0 if rel.contains("apple-touch-icon") => SCORE_APPLE_TOUCH,
        0 => SCORE_UNSIZED,
        size => size.min(SCORE_ANY),
    }
}

/// The page's icons and its web app manifest.
fn declared(html: &str, page: &Url) -> (Vec<Candidate>, Option<Url>) {
    let lower = html.to_ascii_lowercase();
    let base = tags(html, &lower, "<base ")
        .first()
        .and_then(|tag| admitted(&attr(tag, "href"), page))
        .unwrap_or_else(|| page.clone());
    let (mut icons, mut manifest) = (Vec::new(), None);
    for tag in tags(html, &lower, "<link ") {
        let rel = attr(tag, "rel").to_ascii_lowercase();
        let named = |word: &str| rel.split_ascii_whitespace().any(|r| r == word);
        let is_icon = named("icon") || named("mask-icon") || named("fluid-icon");
        let Some(url) = admitted(&attr(tag, "href"), &base) else {
            continue;
        };
        if is_icon || rel.contains("apple-touch-icon") {
            let kind = attr(tag, "type").to_ascii_lowercase();
            let score = score(&rel, &kind, &attr(tag, "sizes"));
            icons.push(Candidate { score, url });
        } else if named("manifest") && manifest.is_none() {
            manifest = Some(url);
        }
    }
    (icons, manifest)
}

fn from_manifest(raw: &[u8], at: &Url) -> Vec<Candidate> {
    let parsed: Value = serde_json::from_slice(raw).unwrap_or_default();
    let icons = parsed["icons"].as_array().map_or(&[][..], Vec::as_slice);
    icons
        .iter()
        .filter_map(|icon| {
            let text = |key: &str| icon[key].as_str().unwrap_or("");
            let score = score("", &text("type").to_ascii_lowercase(), text("sizes"));
            let url = admitted(icon["src"].as_str()?, at)?;
            Some(Candidate { score, url })
        })
        .collect()
}

/// Well-known paths on the host and its apex: vendors often serve icons only from `example.com`.
fn guesses(page: &Url) -> Vec<Candidate> {
    let host = page.host_str().unwrap_or("");
    let labels: Vec<&str> = host.split('.').collect();
    let mut hosts = vec![host.to_owned()];
    if labels.len() > 2 && page.domain().is_some() {
        hosts.push(labels[labels.len() - 2..].join("."));
    }
    const PATHS: [(&str, u32); 4] = [
        ("apple-touch-icon.png", SCORE_GUESS + 2),
        ("apple-touch-icon-precomposed.png", SCORE_GUESS + 1),
        ("favicon.ico", SCORE_GUESS),
        ("favicon.png", SCORE_GUESS - 1),
    ];
    let mut out = Vec::new();
    for host in hosts {
        for (path, score) in PATHS {
            if let Ok(url) = validate_public_https_url(&format!("https://{host}/{path}")) {
                out.push(Candidate { score, url });
            }
        }
    }
    out
}

/// Best first, each address once, and few enough that one card is never twenty requests.
fn ranked(mut found: Vec<Candidate>) -> Vec<Candidate> {
    found.sort_by_key(|c| std::cmp::Reverse(c.score));
    let mut seen = std::collections::HashSet::new();
    found.retain(|c| seen.insert(c.url.clone()));
    found.truncate(MAX_CANDIDATES);
    found
}

/// The bytes decide: blocked requests often answer an HTML page labelled `image/png`.
fn image_mime(declared: &str, bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() < MIN_ICON_BYTES {
        return None;
    }
    let raster = match bytes {
        [0x89, b'P', b'N', b'G', ..] => Some("image/png"),
        [0xff, 0xd8, 0xff, ..] => Some("image/jpeg"),
        [b'G', b'I', b'F', b'8', ..] => Some("image/gif"),
        [0, 0, 1, 0, ..] => Some("image/x-icon"),
        b if b.starts_with(b"RIFF") && b[8..].starts_with(b"WEBP") => Some("image/webp"),
        _ => None,
    };
    raster.or_else(|| {
        let head = String::from_utf8_lossy(&bytes[..bytes.len().min(1024)]).to_ascii_lowercase();
        let svg = head.contains("<svg") || declared.to_ascii_lowercase().contains("svg");
        svg.then_some("image/svg+xml")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page() -> Url {
        Url::parse("https://app.example.com/docs/").unwrap()
    }

    #[test]
    fn declared_icons_rank_above_guesses_and_private_addresses_are_dropped() {
        let html = r#"<base href="/static/"><LINK rel="shortcut icon" href=small.ico sizes="16x16">
            <link rel='apple-touch-icon' href='touch.png'><link rel="icon" type="image/svg+xml" href="/m.svg">
            <link rel="icon" href="https://127.0.0.1/x.png" sizes="512x512">
            <link rel="stylesheet" href="a.css"><link rel="manifest" href="/app.webmanifest">"#;
        let (mut icons, manifest) = declared(html, &page());
        assert_eq!(manifest.unwrap().path(), "/app.webmanifest");
        icons.extend(guesses(&page()));
        let order: Vec<String> = ranked(icons).iter().map(|c| c.url.to_string()).collect();
        assert_eq!(order[0], "https://app.example.com/m.svg");
        assert_eq!(order[1], "https://app.example.com/static/touch.png");
        assert_eq!(order.len(), MAX_CANDIDATES);
        assert!(order.iter().any(|u| u.starts_with("https://example.com/")));
        assert!(order.iter().all(|u| !u.contains("127.0")));
    }

    #[test]
    fn the_bytes_decide_whether_it_is_an_image() {
        let html = [b"<html>blocked</html>".as_slice(), &[b' '; 64]].concat();
        assert_eq!(image_mime("image/png", &html), None);
        let png = [b"\x89PNG\r\n\x1a\n".as_slice(), &[0; 64]].concat();
        assert_eq!(
            image_mime("application/octet-stream", &png),
            Some("image/png")
        );
        assert_eq!(image_mime("image/png", &png[..20]), None);
    }
}
