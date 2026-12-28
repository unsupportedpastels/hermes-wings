//! Loopback HTML wrapper route (`/__wings/youtube/<id>`) for YouTube embeds.
//!
//! When an inline embed is hosted inside a non-HTTP(S) shell document (such as
//! `about:blank`), serving the `youtube-nocookie.com` iframe from a loopback
//! `http://127.0.0.1:<port>` page provides a valid HTTP referrer so playback
//! avoids YouTube error 153.

use std::io::Write;
// wings:loopback-only
use std::net::TcpStream;

use crate::embed::http::has_ctl;

use super::write_json_error_opt;

/// Exact namespace path (without trailing slash) for the YouTube wrapper route.
pub const YOUTUBE_EMBED_PATH: &str = "/__wings/youtube";
/// Path prefix for individual YouTube embed wrapper documents.
pub const YOUTUBE_EMBED_PREFIX: &str = "/__wings/youtube/";
/// Required length of a YouTube video identifier (`^[A-Za-z0-9_-]{11}$`).
pub const YOUTUBE_VIDEO_ID_LEN: usize = 11;
/// Strict Content-Security-Policy emitted on `/__wings/youtube/<id>` responses.
pub const YOUTUBE_EMBED_CSP: &str = "default-src 'none'; \
     frame-src https://www.youtube-nocookie.com; \
     style-src 'unsafe-inline'; \
     object-src 'none'; \
     base-uri 'none'; \
     form-action 'none'";
/// Permissions-Policy `allow` attribute granted to the embedded YouTube iframe.
pub const YOUTUBE_IFRAME_ALLOW: &str = "accelerometer; autoplay; clipboard-write; \
     encrypted-media; gyroscope; picture-in-picture; web-share; fullscreen";

/// Validated query parameters accepted on [`YOUTUBE_EMBED_PREFIX`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct YouTubeEmbedQuery {
    /// `modestbranding` query flag (`0` or `1`, defaults to `1`).
    pub modestbranding: u8,
    /// `rel` query flag (`0` or `1`, defaults to `0`).
    pub rel: u8,
    /// Optional numeric start offset in seconds.
    pub start: Option<u32>,
}

impl Default for YouTubeEmbedQuery {
    fn default() -> Self {
        Self {
            modestbranding: 1,
            rel: 0,
            start: None,
        }
    }
}

/// Returns `true` when `raw_path` targets `/__wings/youtube` or `/__wings/youtube/...`.
pub fn is_youtube_embed_path(raw_path: &str) -> bool {
    raw_path == YOUTUBE_EMBED_PATH || raw_path.starts_with(YOUTUBE_EMBED_PREFIX)
}

/// Returns `true` when `id` matches `^[A-Za-z0-9_-]{11}$`.
pub fn is_valid_youtube_id(id: &str) -> bool {
    id.len() == YOUTUBE_VIDEO_ID_LEN
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// Extracts and validates the 11-character YouTube video ID from `raw_path`.
pub fn parse_youtube_embed_id(raw_path: &str) -> Option<&str> {
    let id = raw_path.strip_prefix(YOUTUBE_EMBED_PREFIX)?;
    is_valid_youtube_id(id).then_some(id)
}

/// Parses and strictly validates the optional raw query string for
/// `/__wings/youtube/<id>`. Accepts only numeric `modestbranding` (`0` or `1`),
/// `rel` (`0` or `1`), and `start` (non-negative `u32` seconds), rejecting
/// duplicate, unknown, percent-encoded, whitespace, or control-character input.
pub fn parse_youtube_embed_query(query: Option<&str>) -> Option<YouTubeEmbedQuery> {
    let Some(raw) = query.filter(|q| !q.is_empty()) else {
        return Some(YouTubeEmbedQuery::default());
    };
    if has_ctl(raw)
        || raw
            .bytes()
            .any(|b| matches!(b, b'%' | b'\\' | b'#') || b.is_ascii_whitespace())
    {
        return None;
    }
    let mut modestbranding: Option<u8> = None;
    let mut rel: Option<u8> = None;
    let mut start: Option<u32> = None;
    for pair in raw.split('&') {
        let (key, val) = pair.split_once('=')?;
        match key {
            "modestbranding" if modestbranding.is_none() && matches!(val, "0" | "1") => {
                modestbranding = Some(if val == "1" { 1 } else { 0 });
            }
            "rel" if rel.is_none() && matches!(val, "0" | "1") => {
                rel = Some(if val == "1" { 1 } else { 0 });
            }
            "start"
                if start.is_none()
                    && !val.is_empty()
                    && val.len() <= 10
                    && val.bytes().all(|b| b.is_ascii_digit()) =>
            {
                start = Some(val.parse::<u32>().ok()?);
            }
            _ => return None,
        }
    }
    Some(YouTubeEmbedQuery {
        modestbranding: modestbranding.unwrap_or(1),
        rel: rel.unwrap_or(0),
        start,
    })
}

/// Builds the canonical `https://www.youtube-nocookie.com/embed/<id>?...` URL
/// for a validated video `id` and [`YouTubeEmbedQuery`]. Returns `None` if `id`
/// does not match `^[A-Za-z0-9_-]{11}$`.
pub fn build_youtube_iframe_url(id: &str, query: YouTubeEmbedQuery) -> Option<String> {
    if !is_valid_youtube_id(id) || query.modestbranding > 1 || query.rel > 1 {
        return None;
    }
    let mut url = format!(
        "https://www.youtube-nocookie.com/embed/{id}?modestbranding={}&rel={}",
        query.modestbranding, query.rel
    );
    if let Some(start) = query.start {
        url.push_str(&format!("&start={start}"));
    }
    Some(url)
}

/// Renders the standalone loopback HTML wrapper page for a validated YouTube
/// `id` and [`YouTubeEmbedQuery`]. Returns `None` when validation fails.
pub fn render_youtube_embed_html(id: &str, query: YouTubeEmbedQuery) -> Option<String> {
    let iframe_url = build_youtube_iframe_url(id, query)?;
    let escaped_url = iframe_url.replace('&', "&amp;");
    Some(format!(
        "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>YouTube</title>\
         <style>html,body,iframe{{margin:0;padding:0;width:100%;height:100%;\
         border:0;overflow:hidden;background:#000;display:block;}}</style></head>\
         <body><iframe src=\"{escaped_url}\" title=\"YouTube video player\" \
         allow=\"{YOUTUBE_IFRAME_ALLOW}\" referrerpolicy=\"strict-origin-when-cross-origin\" \
         scrolling=\"no\" allowfullscreen></iframe></body></html>\n"
    ))
}

/// Returns `true` when `Sec-Fetch-Site` is acceptable for a GET/HEAD
/// `/__wings/youtube/<id>` iframe navigation (permits `same-origin`, `none`,
/// or `cross-site` when `Sec-Fetch-Dest` is absent or `iframe`, since the outer
/// `about:blank` inline preview shell has an opaque origin).
pub(super) fn validate_youtube_fetch_site(headers: &[(String, String)]) -> bool {
    let mut dest_allows_cross_site = true;
    for (name, value) in headers {
        if name == "sec-fetch-dest" && value != "iframe" {
            dest_allows_cross_site = false;
        }
    }
    for (name, value) in headers {
        if name == "sec-fetch-site" {
            let ok = value == "same-origin"
                || value == "none"
                || (value == "cross-site" && dest_allows_cross_site);
            if !ok {
                return false;
            }
        }
    }
    true
}

/// Serves a GET/HEAD request targeting `/__wings/youtube/<id>` on the loopback
/// server with strict validation and CSP headers.
pub(super) fn handle_youtube_embed_request(
    stream: &mut TcpStream, // wings:loopback-only
    raw_path: &str,
    raw_query: Option<&str>,
    is_head: bool,
) {
    let Some(id) = parse_youtube_embed_id(raw_path) else {
        let _ = write_json_error_opt(stream, 400, "invalid_video_id", is_head);
        return;
    };
    let Some(query) = parse_youtube_embed_query(raw_query) else {
        let _ = write_json_error_opt(stream, 400, "invalid_query", is_head);
        return;
    };
    let Some(html) = render_youtube_embed_html(id, query) else {
        let _ = write_json_error_opt(stream, 400, "invalid_video_id", is_head);
        return;
    };
    let body = html.as_bytes();
    let header = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\
         Content-Length: {}\r\nCache-Control: no-store\r\n\
         Content-Security-Policy: {YOUTUBE_EMBED_CSP}\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Referrer-Policy: strict-origin-when-cross-origin\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    if stream.write_all(header.as_bytes()).is_err() {
        return;
    }
    if !is_head {
        let _ = stream.write_all(body);
    }
    let _ = stream.flush();
}
