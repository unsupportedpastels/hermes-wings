//! Page titles for links shown in the embedded pages.
//!
//! Links can come from tool output, so every request goes through the public
//! HTTPS client: private and local addresses are refused on every redirect,
//! no cookies are sent, and links that carry a one-time token are never opened.

use super::{FetchSpec, run_pub, validate_public_https_url};
use crate::credentials::os_keychain_denied;
use reqwest::Method;
use url::Url;

const MAX_PAGE_BYTES: usize = 2 * 1024 * 1024;
const MAX_TITLE_CHARS: usize = 240;
const SECRET_PARAMS: &[&str] = &[
    "access_token",
    "api_key",
    "apikey",
    "auth_token",
    "authorization",
    "awsaccesskeyid",
    "client_secret",
    "code",
    "credential",
    "credentials",
    "jwt",
    "password",
    "passwd",
    "secret",
    "session_id",
    "signature",
    "token",
    "x-amz-security-token",
    "x-amz-signature",
    "x_amz_security_token",
    "x_amz_signature",
];
const ERROR_TITLES: &[&str] = &[
    "access denied",
    "attention required",
    "captcha",
    "error",
    "forbidden",
    "just a moment",
    "request blocked",
    "too many requests",
];

/// The title of a public `https` page, or `""` when there is none to show.
pub async fn fetch_link_title_async(raw: String) -> String {
    let Some(url) = target(&raw).filter(|_| !os_keychain_denied()) else {
        return String::new();
    };
    let accept = Some("text/html,application/xhtml+xml");
    let spec = FetchSpec(Method::GET, url, accept, None, MAX_PAGE_BYTES, false);
    match run_pub(spec).await {
        Ok((kind, body)) if kind.as_deref().is_none_or(|k| k.contains("html")) => {
            title_of(&String::from_utf8_lossy(&body))
        }
        _ => String::new(),
    }
}
fn target(raw: &str) -> Option<Url> {
    let url = validate_public_https_url(raw).ok()?;
    let secret = url.query_pairs().any(|(k, v)| {
        let k = k.to_ascii_lowercase();
        !v.is_empty() && (SECRET_PARAMS.contains(&k.as_str()) || k.ends_with("_token"))
    });
    (!secret).then_some(url)
}
fn title_of(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    if lower.contains("accounts.google.com/servicelogin") || lower.contains("id=\"identifierid\"") {
        return String::new();
    }
    let found = lower.match_indices("<title").find_map(|(at, tag)| {
        let rest = &lower[at + tag.len()..];
        rest.starts_with(['>', ' ', '\n', '\t', '\r'])
            .then_some(())?;
        let start = at + tag.len() + rest.find('>')? + 1;
        let end = start + lower[start..].find("</title")?;
        html.get(start..end)
    });
    let text = unescape(found.unwrap_or(""));
    let clean: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || c.is_control())
        .collect();
    let joined = clean
        .into_iter()
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let low = joined.to_ascii_lowercase();
    let words = |s: &str| {
        low.split(|c: char| !c.is_ascii_alphanumeric())
            .any(|w| w == s)
    };
    let bad = |s: &&str| {
        if s.contains(' ') {
            low.contains(*s)
        } else {
            words(s)
        }
    };
    if ERROR_TITLES.iter().any(bad) {
        return String::new();
    }
    joined.chars().take(MAX_TITLE_CHARS).collect()
}
fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let name = rest[1..]
            .split_once(';')
            .map(|(n, _)| n)
            .filter(|n| n.len() <= 8);
        let decoded = name.and_then(|n| match n {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            "ndash" => Some('–'),
            "mdash" => Some('—'),
            _ => {
                let num = n.strip_prefix('#')?;
                let hex = num
                    .strip_prefix(['x', 'X'])
                    .map(|h| u32::from_str_radix(h, 16));
                char::from_u32(hex.unwrap_or_else(|| num.parse()).ok()?)
            }
        });
        match (decoded, name) {
            (Some(c), Some(n)) => {
                out.push(c);
                rest = &rest[n.len() + 2..];
            }
            _ => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::{target, title_of};

    #[test]
    fn private_plain_and_one_time_links_are_never_opened() {
        for bad in [
            "http://example.com/",
            "https://127.0.0.1/",
            "https://192.0.2.8/",
            "https://[::1]/",
            "https://localhost/",
            "https://user:pw@example.com/",
            "https://example.com/?token=abc",
            "https://example.com/reset?reset_password_token=abc",
            "https://example.com/?X-Amz-Signature=1",
            "file:///etc/passwd",
            "",
        ] {
            assert!(target(bad).is_none(), "{bad}");
        }
        assert!(target("https://example.com/a?page=2&token=").is_some());
    }

    #[test]
    fn titles_are_cleaned_and_walls_give_none() {
        for (html, want) in [
            (
                "<html><TITLE lang=en>\n A &amp; B &#8211; &#x43;\t</TITLE>",
                "A & B – C",
            ),
            ("<titlebar>x</titlebar><title>Real</title>", "Real"),
            ("<title>Just a moment...</title>", ""),
            ("<title>Site – Error</title>", ""),
            ("<title>Terror birds</title>", "Terror birds"),
            (
                "<title>Docs</title><a href=\"https://accounts.google.com/ServiceLogin\">",
                "",
            ),
            ("<title>É &unknown; &</title>", "É &unknown; &"),
            ("<title>open", ""),
            ("", ""),
        ] {
            assert_eq!(title_of(html), want, "{html}");
        }
        assert_eq!(
            title_of(&format!("<title>{}</title>", "é".repeat(900)))
                .chars()
                .count(),
            240
        );
    }
}
