//! The logo an app's vendor publishes, read from the one public host Desktop reads it from
//! (`lib/connector-tools.ts` `connectorIconUrl`).

use reqwest::Method;
use url::Url;

use super::{E, FetchSpec, Res, ok, run_pub_with, validate_public_https_url};
use crate::credentials::os_keychain_denied;

const HOST: &str = "logos.composio.dev";
/// The largest logo seen is 13 KB.
pub const MAX_LOGO_BYTES: usize = 128 * 1024;
const MAX_SLUG: usize = 64;
/// What a logo is drawn with. Nothing here can load, run or repeat anything.
const TAGS: &[&str] = &[
    "svg",
    "g",
    "path",
    "rect",
    "circle",
    "ellipse",
    "line",
    "polygon",
    "polyline",
    "defs",
    "linearGradient",
    "radialGradient",
    "stop",
    "clipPath",
    "mask",
    "pattern",
    "filter",
    "title",
    "desc",
    "feBlend",
    "feColorMatrix",
    "feComposite",
    "feFlood",
    "feGaussianBlur",
    "feMerge",
    "feMergeNode",
    "feOffset",
];

/// Where the logo of `slug` is, for a name that is an app's slug and nothing else.
pub fn app_logo_url(slug: &str) -> Option<String> {
    let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-');
    let valid = (1..=MAX_SLUG).contains(&slug.len()) && slug.bytes().all(plain);
    valid.then(|| format!("https://{HOST}/api/{slug}"))
}

fn validate(raw: &str) -> Res<Url> {
    let url = validate_public_https_url(raw)?;
    ok(url.host_str() == Some(HOST), E::DisallowedHost)?;
    Ok(url)
}

/// Fetches the logo of `slug`: a drawing that refers to nothing outside itself.
pub async fn fetch_app_logo_async(slug: String) -> Res<Vec<u8>> {
    ok(!os_keychain_denied(), E::Disabled)?;
    let url = app_logo_url(&slug).ok_or(E::InvalidUrl("Not an app name."))?;
    let accept = Some("image/svg+xml");
    let spec = FetchSpec(
        Method::GET,
        validate(&url)?,
        accept,
        None,
        MAX_LOGO_BYTES,
        false,
    );
    let (kind, bytes) = run_pub_with(spec, validate).await?;
    let svg = kind.is_some_and(|k| k.trim().to_ascii_lowercase().starts_with("image/svg+xml"));
    ok(
        svg && is_plain_svg(&bytes),
        E::InvalidImage("Unsupported logo."),
    )?;
    Ok(bytes)
}

/// True for a drawing of plain shapes, whose references all stay inside it.
pub fn is_plain_svg(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let mut drawn = false;
    for (i, _) in text.match_indices('<') {
        let rest = &text[i + 1..];
        let end = |c: char| c.is_whitespace() || matches!(c, '>' | '/');
        let tag = rest.split(end).next().unwrap_or_default();
        match rest.as_bytes().first() {
            Some(b'/' | b'?') => {}
            Some(b'!') if rest.starts_with("!--") => {}
            // A document type may not declare entities.
            Some(b'!') => {
                let head = rest.split('>').next().unwrap_or_default();
                if !head.starts_with("!DOCTYPE") || head.contains('[') {
                    return false;
                }
            }
            _ if TAGS.contains(&tag) => drawn |= tag == "svg",
            _ => return false,
        }
    }
    let inside = |at: &str| {
        text.match_indices(at).all(|(i, _)| {
            let rest = text[i + at.len()..].trim_start();
            let rest = rest.strip_prefix('=').unwrap_or(rest).trim_start();
            let rest = rest.strip_prefix("&quot;").unwrap_or(rest);
            rest.trim_start_matches(['"', '\'']).starts_with('#')
        })
    };
    drawn && !text.contains("&#") && inside("href") && inside("url(")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_slug_names_a_logo() {
        let url = |slug| app_logo_url(slug);
        assert_eq!(
            url("outlook").as_deref(),
            Some("https://logos.composio.dev/api/outlook")
        );
        let long = "a".repeat(65);
        for bad in [
            "",
            "../x",
            "a/b",
            "a?b",
            "A",
            "a b",
            "a%2f",
            "\u{e9}",
            long.as_str(),
        ] {
            assert_eq!(url(bad), None, "{bad}");
        }
        assert!(validate("https://logos.composio.dev/api/x").is_ok());
        for other in [
            "https://evil.example/x",
            "http://logos.composio.dev/x",
            "https://127.0.0.1/",
        ] {
            assert!(validate(other).is_err(), "{other}");
        }
    }

    #[test]
    fn a_logo_may_only_draw() {
        let svg = |inner: &str| format!("<svg xmlns=\"http://www.w3.org/2000/svg\">{inner}</svg>");
        let good = [
            "<path d=\"M0 0\"/>",
            "<defs><linearGradient id=\"a\"/></defs><rect fill=\"url(#a)\"/>",
            "<linearGradient xlink:href=\"#a\"/>",
            "<!-- note --><g style=\"fill:url(&quot;#a&quot;)\"/>",
        ];
        for inner in good {
            assert!(is_plain_svg(svg(inner).as_bytes()), "{inner}");
        }
        let head = "<?xml version=\"1.0\"?><!DOCTYPE svg PUBLIC \"-//W3C//DTD SVG 1.1//EN\">";
        assert!(is_plain_svg(format!("{head}{}", svg(good[0])).as_bytes()));
        for inner in [
            "<script>x</script>",
            "<image href=\"file:///etc/passwd\"/>",
            "<use href=\"#a\"/>",
            "<foreignObject/>",
            "<style>a{}</style>",
            "<linearGradient href=\"https://evil.example\"/>",
            "<rect fill=\"url(https://evil.example)\"/>",
            "<rect fill=\"&#117;rl(x)\"/>",
        ] {
            assert!(!is_plain_svg(svg(inner).as_bytes()), "{inner}");
        }
        let bomb = format!("<!DOCTYPE svg [<!ENTITY a \"b\">]>{}", svg(""));
        assert!(!is_plain_svg(bomb.as_bytes()));
        assert!(!is_plain_svg(b"<html></html>") && !is_plain_svg(&[0xff]));
    }

    #[test]
    fn isolation_blocks_the_request() {
        crate::credentials::deny_os_keychain();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let got = runtime.block_on(fetch_app_logo_async("outlook".into()));
        assert_eq!(got, Err(E::Disabled));
    }
}
