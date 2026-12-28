//! Transparent plugin layer above the native chat.
//!
//! GPUI composites its own native views beneath its content and treats them as opaque,
//! so a layer that must show the chat through itself, and let clicks fall through to
//! it, is attached beside GPUI's view instead. Only macOS can do that here:
//!
//! - **Windows**: the chat is a DirectComposition surface. A child-window WebView2 is
//!   not blended over it, and visual hosting needs a second composition target plus
//!   hand-forwarded mouse, pen, cursor and accessibility input.
//! - **Linux**: neither X11 nor Wayland blends a child window over the surface GPUI
//!   renders to, and Wayland gives an application no way to keep a separate transparent
//!   window in place above another one.
//!
//! Both report [`PluginOverlayError::Unsupported`], and plugins keep running without it.

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{App, Bounds, Pixels, Window};

use crate::backend::{BrowserHost, WebViewBackend};
use crate::events::{WebViewConfig, WebViewInitOptions};
use crate::guards::real_web_view_denied;
use crate::recording::RecordingWebView;

/// How long after a press on a plugin control its page may still take the keyboard.
pub const OVERLAY_GESTURE_WINDOW: Duration = Duration::from_secs(2);

/// Why no transparent layer exists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PluginOverlayError {
    /// The platform cannot blend a web view above the native chat.
    Unsupported,
    /// Creating or attaching the view failed.
    CreateFailed(String),
}

impl fmt::Display for PluginOverlayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => {
                f.write_str("this platform cannot show plugins above the native chat")
            }
            Self::CreateFailed(why) => write!(f, "failed to create the plugin layer: {why}"),
        }
    }
}

impl std::error::Error for PluginOverlayError {}

/// How the layer is shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OverlayVisibility {
    /// Nothing to draw. The page keeps running, since it also hosts other plugin work.
    #[default]
    Parked,
    /// A native dialog or menu is open above the chat. The page slows its animation down.
    Covered,
    Shown,
}

/// The native side of the layer. All rectangles are logical pixels.
pub trait PluginOverlayLayer {
    /// Moves the layer to `frame`, measured from the top left of the window content.
    fn set_frame(&mut self, frame: Bounds<Pixels>);
    fn set_visibility(&mut self, visibility: OverlayVisibility);
    /// Clips the layer's four corners to `radius_pt` logical points (`0.0` removes clipping).
    fn set_corner_radius(&mut self, _radius_pt: f32) {}
    /// Replaces the areas, relative to the layer, that take clicks instead of the chat.
    fn set_regions(&mut self, regions: &[[f32; 4]]);
    /// Whether the page has keyboard input.
    fn holds_keyboard(&self) -> bool;
    fn take_keyboard(&mut self);
    /// Gives keyboard input back to the native window content.
    fn release_keyboard(&mut self);
    /// When the user last pressed a plugin control.
    fn last_press(&self) -> Option<Instant>;
}

/// Returns `true` when `(x, y)` is inside any clickable area.
pub fn region_hit(regions: &[[f32; 4]], x: f32, y: f32) -> bool {
    regions
        .iter()
        .any(|&[left, top, w, h]| x >= left && y >= top && x < left + w && y < top + h)
}

/// A web view together with the transparent layer that shows it.
pub struct PluginOverlayWebView {
    // Detach the layer before the web view goes away.
    pub layer: Box<dyn PluginOverlayLayer>,
    pub backend: Box<dyn WebViewBackend>,
}

/// Creates a web view shown as a transparent, click-through layer above `window`.
///
/// Add [`crate::embed::CHAT_OVERLAY_HANDLER`] to the bridge handlers in `options`.
pub fn new_plugin_overlay_web_view(
    config: &WebViewConfig,
    options: &WebViewInitOptions,
    host: BrowserHost,
    window: &mut Window,
    _cx: &mut App,
) -> Result<PluginOverlayWebView, PluginOverlayError> {
    if real_web_view_denied() {
        return Ok(PluginOverlayWebView {
            layer: Box::new(RecordingOverlayLayer::default()),
            backend: Box::new(RecordingWebView::with_options(config, options, host)),
        });
    }
    #[cfg(target_os = "macos")]
    {
        crate::macos::new_plugin_overlay(config, options, host, window)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (host, window);
        Err(PluginOverlayError::Unsupported)
    }
}

/// What a [`RecordingOverlayLayer`] was told, for tests.
#[derive(Clone, Debug, Default)]
pub struct OverlayLayerLog {
    pub frame: Option<Bounds<Pixels>>,
    pub corner_radius: f32,
    pub visibility: OverlayVisibility,
    pub regions: Vec<[f32; 4]>,
    pub holds_keyboard: bool,
    pub last_press: Option<Instant>,
    /// Number of native calls, to prove that an idle layer costs none.
    pub calls: usize,
}

/// Inert layer that records what it is told.
#[derive(Clone, Default)]
pub struct RecordingOverlayLayer(pub Rc<RefCell<OverlayLayerLog>>);

impl RecordingOverlayLayer {
    fn edit(&self, f: impl FnOnce(&mut OverlayLayerLog)) {
        let mut log = self.0.borrow_mut();
        log.calls += 1;
        f(&mut log);
    }

    /// Presses a point of the layer the way the platform would route a click.
    ///
    /// Returns `true` when the plugin page takes it and `false` when the chat does.
    pub fn press(&self, x: f32, y: f32, now: Instant) -> bool {
        let mut log = self.0.borrow_mut();
        let hit = log.visibility == OverlayVisibility::Shown && region_hit(&log.regions, x, y);
        if hit {
            (log.last_press, log.holds_keyboard) = (Some(now), true);
        }
        hit
    }
}

impl PluginOverlayLayer for RecordingOverlayLayer {
    fn set_frame(&mut self, frame: Bounds<Pixels>) {
        self.edit(|log| log.frame = Some(frame));
    }
    fn set_visibility(&mut self, visibility: OverlayVisibility) {
        self.edit(|log| log.visibility = visibility);
    }
    fn set_corner_radius(&mut self, radius_pt: f32) {
        self.edit(|log| log.corner_radius = radius_pt);
    }
    fn set_regions(&mut self, regions: &[[f32; 4]]) {
        self.edit(|log| log.regions = regions.to_vec());
    }
    fn holds_keyboard(&self) -> bool {
        self.0.borrow().holds_keyboard
    }
    fn take_keyboard(&mut self) {
        self.edit(|log| log.holds_keyboard = true);
    }
    fn release_keyboard(&mut self) {
        self.edit(|log| log.holds_keyboard = false);
    }
    fn last_press(&self) -> Option<Instant> {
        self.0.borrow().last_press
    }
}

#[cfg(test)]
mod tests {
    use super::{
        OverlayVisibility, PluginOverlayLayer, RecordingOverlayLayer, new_plugin_overlay_web_view,
        region_hit,
    };
    use crate::backend::BrowserHost;
    use crate::events::{WebViewConfig, WebViewInitOptions};
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::time::Instant;

    #[test]
    fn clicks_fall_through_except_inside_regions_of_a_shown_layer() {
        let regions = [[10.0, 20.0, 30.0, 40.0]];
        assert!(region_hit(&regions, 10.0, 20.0) && region_hit(&regions, 39.9, 59.9));
        for (x, y) in [(9.9, 30.0), (40.0, 30.0), (20.0, 60.0), (f32::NAN, 30.0)] {
            assert!(!region_hit(&regions, x, y), "({x}, {y})");
        }
        let mut layer = RecordingOverlayLayer::default();
        layer.set_regions(&regions);
        for hidden in [OverlayVisibility::Parked, OverlayVisibility::Covered] {
            layer.set_visibility(hidden);
            assert!(!layer.press(20.0, 30.0, Instant::now()));
        }
        layer.set_visibility(OverlayVisibility::Shown);
        assert!(!layer.press(5.0, 5.0, Instant::now()) && !layer.holds_keyboard());
        assert!(layer.press(20.0, 30.0, Instant::now()) && layer.holds_keyboard());
    }

    #[gpui::test]
    fn tests_get_a_recording_layer(cx: &mut gpui::TestAppContext) {
        let window = cx.add_empty_window();
        window.update(|window, cx| {
            let log = || Rc::new(RefCell::new(Vec::new()));
            let host = BrowserHost::recording(log(), Rc::new(RefCell::new(Vec::new())), None);
            let made = new_plugin_overlay_web_view(
                &WebViewConfig::default(),
                &WebViewInitOptions::default(),
                host,
                window,
                cx,
            );
            assert!(made.is_ok_and(|m| !m.layer.holds_keyboard()));
        });
    }
}
