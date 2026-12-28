//! Inline preview inspection and bridge simulation helpers for [`RecordingWebView`].

use super::RecordingWebView;
use crate::events::{INLINE_PREVIEW_BRIDGE_HANDLER, is_inline_preview_message_allowed};

impl RecordingWebView {
    /// Returns whether this view was created with an ephemeral data store.
    pub fn is_ephemeral(&self) -> bool {
        self.inner.lock().unwrap().init_options.ephemeral
    }

    /// Returns whether the `hermes-preview:` local file scheme is enabled.
    pub fn allow_local_file_scheme(&self) -> bool {
        let r = self.inner.lock().unwrap();
        r.init_options.allow_local_file_scheme && !r.init_options.ephemeral
    }

    /// Returns the most recent HTML body passed to [`crate::WebViewBackend::load_html`].
    pub fn last_html(&self) -> Option<String> {
        self.inner.lock().unwrap().last_html.clone()
    }

    /// Simulates an inbound `wingsInlinePreview` bridge message with strict
    /// main-frame, source-URL (`""` or `"about:blank"`), and 8 KiB payload enforcement.
    pub fn simulate_inline_preview_message(
        &self,
        source_url: &str,
        main_frame: bool,
        payload: &str,
    ) -> bool {
        let ok = {
            let r = self.inner.lock().unwrap();
            is_inline_preview_message_allowed(
                source_url,
                main_frame,
                payload,
                r.partition == crate::bridge::PORTAL_PARTITION,
                &r.init_options.bridge_handlers,
            )
        };
        if ok {
            self.emit_bridge_message(INLINE_PREVIEW_BRIDGE_HANDLER, payload);
        }
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::RecordingWebView;
    use crate::backend::{BrowserHost, WebViewBackend};
    use crate::events::{LoadRefused, WebViewConfig, WebViewInitOptions};

    #[test]
    fn allow_local_file_scheme_matches_effective_ephemeral_setting() {
        let cfg = WebViewConfig {
            profile: Some("work".into()),
        };
        for (raw, ephemeral, expected) in [
            (true, false, true),
            (false, false, false),
            (true, true, false),
            (false, true, false),
        ] {
            let opts = WebViewInitOptions {
                allow_local_file_scheme: raw,
                ephemeral,
                ..WebViewInitOptions::default()
            };
            let mut rec = RecordingWebView::with_options(
                &cfg,
                &opts,
                BrowserHost::recording(Default::default(), Default::default(), None),
            );
            assert_eq!(rec.allow_local_file_scheme(), expected);
            assert_eq!(rec.init_options().allow_local_file_scheme, raw);
            if !expected {
                assert_eq!(
                    rec.load_file("/etc/hosts"),
                    Err(LoadRefused::FileNotAllowed)
                );
                assert!(
                    rec.simulate_preview_request("hermes-preview://tok/a.html", true, None)
                        .is_none()
                );
            }
        }
    }
}
