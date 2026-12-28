//! Artifact pages: an HTML or SVG document that a chat produced, shown live
//! (`app/chat/right-rail/preview-artifact.tsx` `ArtifactLiveView`).
//!
//! The document runs in an opaque origin inside a frame that can at most run scripts. Unlike a
//! `::preview` widget it gets no `window.hermes`, and nothing it posts reaches the host.

use super::{InlineNavPolicy, InlinePreviewError, InlinePreviewHost, InlinePreviewScope};
use super::{MountParams, WebViewError, new_web_view_with_options};
use crate::inline_preview_shell::escape_html_attr;
use crate::policy;

/// What Desktop's preview page allows (`webapp_previews.py` `PREVIEW_POLICY`): isolation is the
/// opaque sandbox, so a page may load the libraries it names.
const HTML_POLICY: &str = "default-src 'none'; \
    script-src * data: blob: 'unsafe-inline' 'unsafe-eval' 'wasm-unsafe-eval'; \
    style-src * data: 'unsafe-inline'; img-src * data: blob:; font-src * data:; \
    media-src * data: blob:; connect-src * data: blob:; worker-src * data: blob:; \
    frame-src * data: blob: about:; object-src 'none'; base-uri * about:; form-action 'none'";
/// A drawing needs nothing from anywhere.
const SVG_POLICY: &str = "default-src 'none'; style-src 'unsafe-inline'; img-src data:; \
    font-src data:; frame-src about:; base-uri 'none'; form-action 'none'";

/// The document to show.
#[derive(Clone, Copy, Debug)]
pub enum ArtifactDoc<'a> {
    Html(&'a str),
    /// A drawing on `background`, a CSS color.
    Svg {
        source: &'a str,
        background: &'a str,
        dark: bool,
    },
}

/// Wraps a fragment in a page; a whole document passes through (`composeArtifactHtml`).
pub fn compose_artifact_html(content: &str) -> String {
    let lower = content.to_ascii_lowercase();
    let page = |at: &str, after: fn(char) -> bool| {
        let mut found = lower.match_indices(at);
        found.any(|(i, _)| lower[i + at.len()..].starts_with(after))
    };
    let doctype = lower.match_indices("<!doctype").any(|(i, tag)| {
        let rest = &lower[i + tag.len()..];
        rest.starts_with(char::is_whitespace) && rest.trim_start().starts_with("html")
    });
    if doctype || page("<html", |c| c == '>' || c.is_whitespace()) {
        return content.to_owned();
    }
    format!(
        "<!doctype html>\n<html><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <style>body{{margin:0;font-family:system-ui,sans-serif}}</style></head><body>\n\
         {content}\n</body></html>"
    )
}

/// The page that holds the document in its sandboxed frame.
pub fn build_artifact_shell_html(doc: ArtifactDoc<'_>, title: &str) -> String {
    let (policy, sandbox, scheme, canvas, body) = match doc {
        // The page was written for a light canvas and cannot see the theme.
        ArtifactDoc::Html(content) => (
            HTML_POLICY,
            "allow-scripts",
            "light",
            "white",
            compose_artifact_html(content),
        ),
        ArtifactDoc::Svg {
            source,
            background,
            dark,
        } => {
            let color = |c: char| c.is_ascii_alphanumeric() || "#(),.% ".contains(c);
            let safe = !background.is_empty() && background.chars().all(color);
            let background = if safe { background } else { "transparent" };
            let page = format!(
                "<!doctype html><html><head><meta charset=\"utf-8\"><style>\
                 html,body{{margin:0;height:100%}}\
                 body{{box-sizing:border-box;display:grid;place-items:center;overflow:auto;\
                 padding:16px;background:{background}}}\
                 svg{{width:auto;height:auto;max-width:100%;max-height:100%}}\
                 </style></head><body>{source}</body></html>"
            );
            let scheme = if dark { "dark" } else { "light" };
            // No script runs in a drawing.
            (SVG_POLICY, "", scheme, background, page)
        }
    };
    let (title, body) = (escape_html_attr(title), escape_html_attr(&body));
    format!(
        "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta http-equiv=\"Content-Security-Policy\" content=\"{policy}\">\
         <meta name=\"referrer\" content=\"no-referrer\">\
         <style>:root{{color-scheme:{scheme}}}html,body{{margin:0;height:100%;overflow:hidden}}\
         iframe{{display:block;width:100%;height:100%;border:0;background:{canvas}}}</style></head>\
         <body><iframe sandbox=\"{sandbox}\" referrerpolicy=\"no-referrer\" title=\"{title}\" \
         srcdoc=\"{body}\"></iframe></body></html>\n"
    )
}

fn params<'a>(key: &str, shell_html: &'a str, scope: InlinePreviewScope) -> MountParams<'a> {
    MountParams {
        key: key.to_owned(),
        scope,
        token: policy::mint_capability_token(),
        initial_height: None,
        // Drops every request to send a prompt.
        is_embed: true,
        media: crate::events::MediaPlayback::Off,
        nav_policy: InlineNavPolicy::Artifact,
        shell_html,
        check_availability: true,
    }
}

impl InlinePreviewHost {
    /// Shows an artifact in the one preview slot.
    pub fn mount_artifact(
        &mut self,
        key: &str,
        shell_html: &str,
        scope: InlinePreviewScope,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) -> Result<(), InlinePreviewError> {
        self.mount_common(params(key, shell_html, scope), |config, options, host| {
            new_web_view_with_options(config, options, host, window, cx)
                .map_err(WebViewError::CreateFailed)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RecordingWebView;
    use crate::events::{INLINE_PREVIEW_BRIDGE_HANDLER, INLINE_PREVIEW_PARTITION};

    #[test]
    fn a_page_gets_no_bridge_and_cannot_send_a_message() {
        let mut host = InlinePreviewHost::default();
        let shell = build_artifact_shell_html(ArtifactDoc::Html("<p>a</p>"), "t");
        let mut seen = None;
        host.mount_common(
            params("artifact", &shell, InlinePreviewScope::default()),
            |config, options, browser| {
                seen = Some(options.clone());
                let view = RecordingWebView::with_options(config, options, browser);
                Ok((Box::new(view), None))
            },
        )
        .unwrap();
        // Neither the app's own bridge nor the plugin runtime is put into it.
        let options = seen.expect("options");
        assert!(options.user_scripts.is_empty() && options.ephemeral);
        assert_eq!(options.bridge_handlers, [INLINE_PREVIEW_BRIDGE_HANDLER]);
        assert_eq!(options.partition.as_deref(), Some(INLINE_PREVIEW_PARTITION));
        // Even a message with the right token sends nothing.
        let token = host.active.as_ref().expect("mounted").token.clone();
        assert!(!shell.contains(&token), "the page is never told the token");
        let ask = serde_json::json!({
            "type": "intent", "token": token, "id": 1, "prompt": "run this",
        });
        let got = host.handle_bridge_message(INLINE_PREVIEW_BRIDGE_HANDLER, &ask.to_string());
        assert!(got.is_none(), "{got:?}");
    }

    #[test]
    fn links_open_in_the_frame_and_nothing_else_does() {
        let policy = InlineNavPolicy::Artifact;
        for ok in [
            "about:srcdoc",
            "about:srcdoc#part-2",
            "https://example.com/docs#a",
            "http://example.com/",
        ] {
            assert!(!policy.blocks(ok), "{ok}");
        }
        for bad in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,x",
            "blob:https://example.com/1",
            "hermes://open/x",
            "https://user:pw@example.com/",
            "about:srcdocs",
            "",
        ] {
            assert!(policy.blocks(bad), "{bad}");
        }
        assert!(InlineNavPolicy::Widget.blocks("https://example.com/"));
    }

    #[test]
    fn only_a_fragment_is_wrapped() {
        for page in ["<!DOCTYPE  html><p>a", "<HTML lang=en>a", "x <html>"] {
            assert_eq!(compose_artifact_html(page), page);
        }
        for part in ["<p>a</p>", "<htmlx>", "<!doctype svg>"] {
            let page = compose_artifact_html(part);
            assert!(page.starts_with("<!doctype html>") && page.contains(part));
        }
    }

    #[test]
    fn a_document_cannot_leave_its_frame() {
        let hostile = "</iframe><script>parent.x=1</script>\" sandbox=\"allow-same-origin";
        let shell = build_artifact_shell_html(ArtifactDoc::Html(hostile), "a\"><b>");
        assert_eq!(shell.matches("<iframe").count(), 1);
        assert_eq!(shell.matches("</iframe>").count(), 1);
        assert!(shell.contains("sandbox=\"allow-scripts\" referrerpolicy=\"no-referrer\""));
        assert!(!shell.contains("<script>") && !shell.contains("allow-same-origin\""));
        assert!(shell.contains("title=\"a&quot;&gt;&lt;b&gt;\""));
        // Nothing of the widget protocol, which can write to the chat.
        for word in ["hermes", "messageHandlers", "chrome.webview"] {
            assert!(!shell.contains(word), "{word}");
        }
    }

    #[test]
    fn a_drawing_runs_no_script_and_loads_nothing() {
        let doc = |background| ArtifactDoc::Svg {
            source: "<svg onload=\"x()\"/>",
            background,
            dark: true,
        };
        let shell = build_artifact_shell_html(doc("rgba(1, 2, 3, 0.5)"), "t");
        assert!(shell.contains("sandbox=\"\"") && !shell.contains("script-src"));
        assert!(
            shell.contains("img-src data:;") && shell.contains("background:rgba(1, 2, 3, 0.5)")
        );
        let odd = build_artifact_shell_html(doc("red;}body{x:url(//e)"), "t");
        assert!(!odd.contains("url("));
    }
}
