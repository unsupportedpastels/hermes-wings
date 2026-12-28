//! Placeholder webview backend for platforms without an embedded OS webview
//! (Linux and Windows).

use crate::backend::{UNSUPPORTED_PLATFORM_MSG, WebViewBackend};
use crate::events::{LoadRefused, NavState, WebViewConfig};
use crate::policy::{self, FilePin};

/// Inert [`WebViewBackend`] used on platforms where no native webview is
/// implemented yet. Rejects loads and script evaluation cleanly without
/// spawning external processes or touching the filesystem.
#[derive(Clone, Debug)]
pub struct StubWebView {
    partition: String,
    nav: NavState,
    inspectable: bool,
}

impl StubWebView {
    /// Creates a new stub webview scoped to the profile in `config`.
    pub fn new(config: &WebViewConfig) -> Self {
        Self {
            partition: policy::partition_for_profile(config.profile.as_deref()),
            nav: NavState::default(),
            inspectable: policy::INSPECTABLE_BY_DEFAULT,
        }
    }

    /// Returns whether the inspector flag was toggled on.
    pub fn is_inspectable(&self) -> bool {
        self.inspectable
    }
}

impl Default for StubWebView {
    fn default() -> Self {
        Self::new(&WebViewConfig::default())
    }
}

impl WebViewBackend for StubWebView {
    fn load_url(&mut self, _url: &str) -> Result<(), LoadRefused> {
        Err(LoadRefused::UnsupportedScheme)
    }

    fn load_file(&mut self, _path_or_url: &str) -> Result<(), LoadRefused> {
        Err(LoadRefused::FileNotAllowed)
    }

    fn load_html(&mut self, _html: &str) {
        self.nav = NavState::default();
    }

    fn set_inspectable(&mut self, on: bool) {
        self.inspectable = on;
    }

    fn go_back(&mut self) {}

    fn go_forward(&mut self) {}

    fn reload(&mut self) {}

    fn stop(&mut self) {
        self.nav.loading = false;
    }

    fn nav_state(&self) -> NavState {
        self.nav.clone()
    }

    fn file_pin(&self) -> Option<FilePin> {
        None
    }

    fn partition(&self) -> String {
        self.partition.clone()
    }

    fn evaluate_script(&mut self, _script: &str, done: Box<dyn FnOnce(Result<String, String>)>) {
        done(Err(UNSUPPORTED_PLATFORM_MSG.into()));
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::StubWebView;
    use crate::{LoadRefused, NavState, WebViewBackend, WebViewConfig};

    #[test]
    fn stub_rejects_loads_and_scripts_without_panicking() {
        let mut stub = StubWebView::new(&WebViewConfig {
            profile: Some("work".into()),
        });
        assert_eq!(stub.partition(), "persist:hermes-preview-work");
        assert!(!stub.is_inspectable());
        assert_eq!(
            stub.load_url("https://example.com/"),
            Err(LoadRefused::UnsupportedScheme)
        );
        assert_eq!(
            stub.load_file("/tmp/a.html"),
            Err(LoadRefused::FileNotAllowed)
        );
        stub.load_html("<p>hi</p>");
        stub.set_inspectable(true);
        assert!(stub.is_inspectable());
        stub.go_back();
        stub.go_forward();
        stub.reload();
        stub.stop();
        assert_eq!(stub.nav_state(), NavState::default());
        assert!(stub.file_pin().is_none());

        let got = Rc::new(RefCell::new(None));
        let slot = got.clone();
        stub.evaluate_script(
            "1+1",
            Box::new(move |res| {
                *slot.borrow_mut() = Some(res);
            }),
        );
        assert!(got.borrow().as_ref().is_some_and(Result::is_err));
    }
}
