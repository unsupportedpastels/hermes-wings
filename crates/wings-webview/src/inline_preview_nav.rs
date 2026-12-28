//! Per-slot navigation allowlist policy for [`super::InlinePreviewHost`].

use crate::embed::server::youtube_embed_page::{parse_youtube_embed_id, parse_youtube_embed_query};
use crate::events::is_inline_preview_blank_url;

const YOUTUBE_NOCOOKIE_ORIGIN: &str = "https://www.youtube-nocookie.com";

#[derive(Clone, Debug, Default)]
pub(super) enum InlineNavPolicy {
    #[default]
    Closed,
    Widget,
    /// An artifact page: its links open in its own frame, which stays an opaque origin.
    Artifact,
    Embed {
        origin: url::Origin,
        youtube_loopback_path: Option<String>,
    },
}

impl InlineNavPolicy {
    pub(super) fn for_embed_url(raw: &str) -> Result<Self, &'static str> {
        let parsed = url::Url::parse(raw).map_err(|_| "embed url is malformed")?;
        if parsed.scheme() == "http" && parsed.host_str() == Some("127.0.0.1") {
            let _ = parse_youtube_embed_id(parsed.path())
                .ok_or("loopback embed url must target /__wings/youtube/<id>")?;
            let _ = parse_youtube_embed_query(parsed.query())
                .ok_or("loopback youtube embed query is invalid")?;
            return Ok(Self::Embed {
                origin: parsed.origin(),
                youtube_loopback_path: Some(parsed.path().to_owned()),
            });
        }
        Ok(Self::Embed {
            origin: parsed.origin(),
            youtube_loopback_path: None,
        })
    }

    /// Returns `true` when `raw_url` must be blocked.
    pub(super) fn blocks(&self, raw_url: &str) -> bool {
        if raw_url.is_empty() || raw_url.chars().any(char::is_control) {
            return true;
        }
        if is_inline_preview_blank_url(raw_url) {
            return false;
        }
        match self {
            Self::Closed => true,
            Self::Widget => !raw_url.eq_ignore_ascii_case("about:srcdoc"),
            Self::Artifact => {
                // `#section` links keep the document.
                let page = raw_url.split('#').next().unwrap_or_default();
                let web = |url: url::Url| {
                    matches!(url.scheme(), "http" | "https")
                        && url.username().is_empty()
                        && url.password().is_none()
                };
                !page.eq_ignore_ascii_case("about:srcdoc")
                    && !url::Url::parse(raw_url).is_ok_and(web)
            }
            Self::Embed {
                origin,
                youtube_loopback_path,
            } => {
                let Ok(parsed) = url::Url::parse(raw_url) else {
                    return true;
                };
                if !parsed.username().is_empty() || parsed.password().is_some() {
                    return true;
                }
                if let Some(allowed_path) = youtube_loopback_path {
                    if parsed.scheme() == "http"
                        && parsed.origin() == *origin
                        && parsed.path() == allowed_path
                        && parse_youtube_embed_query(parsed.query()).is_some()
                    {
                        return false;
                    }
                    return !(parsed.scheme() == "https"
                        && parsed.origin().ascii_serialization() == YOUTUBE_NOCOOKIE_ORIGIN);
                }
                !(parsed.scheme() == "https" && parsed.origin() == *origin)
            }
        }
    }
}
