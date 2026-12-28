//! The plugin host document: the one page that runs every enabled desktop plugin.
//!
//! The page and its runtime are built from Hermes Desktop's sources by
//! `tools/plugin-host-runtime/build.mjs` and checked in under `plugin_host_assets/`.
//! [`PluginHostView`] owns the web view and the loopback listener that serves the page.
//! The listener is separate from the settings page's, so neither moves the other's port.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fmt;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{Bounds, Pixels};
use serde::Serialize;
use serde_json::Value;

use super::chat_overlay::{CHAT_OVERLAY_HANDLER, CHAT_OVERLAY_SCRIPT};
use super::script_escape::escape_js_json;
use super::{EmbedError, PortalLoopbackServer, PortalUpstream};
use crate::backend::WebViewBackend;
use crate::events::WebViewInitOptions;

/// Script message handler name used by the plugin host document.
pub const PLUGIN_HOST_HANDLER: &str = "wingsPluginHost";
/// Loopback path of the plugin host document.
pub const PLUGIN_HOST_PATH: &str = "/__wings/plugin-host";
/// Website data partition of the plugin host document.
pub const PLUGIN_HOST_PARTITION: &str = "persist:hermes-plugin-host";

const PAGE: &str = include_str!("plugin_host_assets/page.html");
const RUNTIME_JS: &str = include_str!("plugin_host_assets/runtime.js");
const RUNTIME_CSS: &str = include_str!("plugin_host_assets/runtime.css");

/// Content type and body of a plugin host resource.
pub(super) fn plugin_host_asset(path: &str) -> Option<(&'static str, &'static str)> {
    match path.strip_prefix(PLUGIN_HOST_PATH)? {
        "" => Some(("text/html; charset=utf-8", PAGE)),
        "/runtime.js" => Some(("text/javascript; charset=utf-8", RUNTIME_JS)),
        "/runtime.css" => Some(("text/css; charset=utf-8", RUNTIME_CSS)),
        _ => None,
    }
}

/// What the document needs before its first script runs.
#[derive(Clone, Debug, Default, Serialize)]
pub struct PluginHostBoot {
    pub handlers: Vec<String>,
    pub storage: BTreeMap<String, String>,
    pub decisions: Value,
    pub state: Value,
    pub theme: Value,
    pub version: String,
}

/// Document-start script handing `boot` to the page.
pub fn plugin_host_boot_script(boot: &PluginHostBoot) -> Result<String, serde_json::Error> {
    let json = escape_js_json(boot)?;
    Ok(format!(
        "Object.defineProperty(window,\"__wingsPluginHostBoot\",{{value:{json}}});"
    ))
}

/// Script delivering one message to the page.
pub fn plugin_host_message_script(
    kind: &str,
    payload: &Value,
) -> Result<String, serde_json::Error> {
    let raw = serde_json::json!({ "type": kind, "payload": payload }).to_string();
    // A string literal, so a `__proto__` key stays data when the page parses it.
    let literal = escape_js_json(&raw)?;
    Ok(format!(
        "window.__wingsPluginHostRecv&&window.__wingsPluginHostRecv({literal})"
    ))
}

/// Web view options for the plugin host document.
pub fn plugin_host_options(boot_script: String) -> WebViewInitOptions {
    WebViewInitOptions {
        partition: Some(PLUGIN_HOST_PARTITION.to_owned()),
        user_scripts: vec![boot_script],
        bridge_handlers: vec![PLUGIN_HOST_HANDLER.to_owned()],
        ephemeral: false,
        allow_local_file_scheme: false,
        media_playback: crate::events::MediaPlayback::Off,
    }
}

/// Options for a page that also draws `chat.overlay`, which must know the overlay module
/// before its first plugin starts.
pub fn plugin_host_overlay_options(boot_script: String) -> WebViewInitOptions {
    let mut options = plugin_host_options(boot_script);
    options.user_scripts.push(CHAT_OVERLAY_SCRIPT.to_owned());
    options
        .bridge_handlers
        .push(CHAT_OVERLAY_HANDLER.to_owned());
    options
}

/// Starts the listener that serves only the plugin host document.
pub fn start_plugin_host_server(
    upstream: Arc<dyn PortalUpstream>,
) -> Result<(PortalLoopbackServer, String), EmbedError> {
    let server = PortalLoopbackServer::for_plugin_host(upstream);
    let addr = server.ensure_started()?;
    Ok((server, format!("http://{addr}")))
}

/// A running plugin host document.
pub struct PluginHostView {
    // Detach the native view before its backend, and the backend before its server.
    native_view: Option<gpui::NativeView>,
    backend: Rc<RefCell<Box<dyn WebViewBackend>>>,
    _server: Option<PortalLoopbackServer>,
    unanswered: Rc<Cell<u32>>,
    failure: Rc<RefCell<Option<String>>>,
}

impl fmt::Debug for PluginHostView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PluginHostView")
            .field("unanswered", &self.unanswered.get())
            .finish_non_exhaustive()
    }
}

impl PluginHostView {
    pub fn new(
        backend: Box<dyn WebViewBackend>,
        native_view: Option<gpui::NativeView>,
        server: Option<PortalLoopbackServer>,
    ) -> Self {
        Self {
            native_view,
            backend: Rc::new(RefCell::new(backend)),
            _server: server,
            unanswered: Rc::default(),
            failure: Rc::default(),
        }
    }

    pub fn native_view(&self) -> Option<&gpui::NativeView> {
        self.native_view.as_ref()
    }

    /// Clips the native layer to `radius_pt` (logical points) on the selected corners.
    pub fn set_corner_clip(&self, radius_pt: f32, mask: crate::events::CornerMask) {
        self.backend.borrow_mut().set_corner_clip(radius_pt, mask);
    }

    /// Shows a child-window web view at `bounds`, or hides it.
    pub fn place(&mut self, bounds: Option<Bounds<Pixels>>, scale: f32, shown: bool) {
        let mut backend = self.backend.borrow_mut();
        backend.sync_bounds(bounds, scale);
        backend.set_visible(shown);
        backend.pump_events();
    }

    /// Runs scripts in the page for as long as it exists.
    pub fn script_runner(&self) -> Rc<dyn Fn(String)> {
        let backend = Rc::downgrade(&self.backend);
        Rc::new(move |script| {
            if let Some(backend) = backend.upgrade() {
                let ignore = Box::new(|_| {});
                backend.borrow_mut().evaluate_script(&script, ignore);
            }
        })
    }

    /// Sends one message to the page.
    pub fn post(&mut self, kind: &str, payload: &Value) {
        if let Ok(script) = plugin_host_message_script(kind, payload) {
            let ignore = Box::new(|_| {});
            self.backend.borrow_mut().evaluate_script(&script, ignore);
        }
    }

    /// Asks the page for a sign of life and returns how many earlier questions are still
    /// open. A crashed page, and one stuck in a loop, never answers.
    pub fn ping(&mut self) -> u32 {
        let open = self.unanswered.get();
        self.unanswered.set(open + 1);
        let unanswered = Rc::clone(&self.unanswered);
        let failure = Rc::clone(&self.failure);
        self.backend.borrow_mut().evaluate_script(
            "typeof window.__wingsPluginHostRecv",
            Box::new(move |result| match result {
                Ok(_) => unanswered.set(0),
                Err(error) => *failure.borrow_mut() = Some(error),
            }),
        );
        open
    }

    /// Why the last question failed, if it did.
    pub fn last_failure(&self) -> Option<String> {
        self.failure.borrow().clone()
    }
}

#[cfg(test)]
#[path = "plugin_host_tests.rs"]
mod tests;
