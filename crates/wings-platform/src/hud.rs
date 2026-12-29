//! Native operations missing from the window abstraction. No persistent observer:
//! owning a Panel owns the registration, and the OS releases it on process exit.
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

#[cfg(target_os = "linux")]
#[path = "hud/x11.rs"]
mod native;
#[cfg(target_os = "macos")]
#[path = "hud/mac.rs"]
mod native;
#[cfg(windows)]
#[path = "hud/windows.rs"]
mod native;

/// Native screen coordinates in logical pixels, measured from the top left.
pub type Rect = [f32; 4];

pub struct Panel(native::Host);

impl Panel {
    /// Probe only when an X11 client needs to offer or invoke the HUD.
    #[cfg(target_os = "linux")]
    pub fn x11_available() -> bool {
        native::available()
    }

    pub fn open(owner: &impl HasWindowHandle) -> Option<Self> {
        let raw = owner.window_handle().ok()?.as_raw();
        native::Host::open(raw).map(Self)
    }

    pub fn pointer(&self, scale: f32) -> Option<[f32; 2]> {
        self.0.pointer(scale)
    }

    /// GPUI reports AppKit work areas relative to each screen.
    pub fn global_area(&self, display: u64, rect: Rect) -> Rect {
        #[cfg(target_os = "macos")]
        return native::global_area(display, rect);
        #[cfg(not(target_os = "macos"))]
        {
            let _ = display;
            rect
        }
    }

    pub fn visibility(&self, window: &impl HasWindowHandle, show: bool) {
        if let Ok(handle) = window.window_handle() {
            self.0.visibility(handle.as_raw(), show);
        }
    }

    pub fn place(&self, window: &impl HasWindowHandle, bounds: Rect, scale: f32, initial: bool) {
        if let Ok(handle) = window.window_handle() {
            self.0.place(handle.as_raw(), bounds, scale, initial);
        }
    }

    /// Clip the unused, transparent part of an idle panel. Without a compositor
    /// X11 would paint it black, and a Win32 tool window would eat mouse clicks.
    pub fn clip(&self, window: &impl HasWindowHandle, height: Option<u16>) {
        #[cfg(any(target_os = "linux", windows))]
        if let Ok(handle) = window.window_handle() {
            self.0.clip(handle.as_raw(), height);
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        let _ = (window, height);
    }

    pub fn register(&mut self, send: impl Fn() + Send + 'static) -> bool {
        self.0.register(Box::new(send))
    }
}

type Fire = Box<dyn Fn() + Send>;

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod native {
    use super::*;
    pub struct Host;
    impl Host {
        pub fn open(_: RawWindowHandle) -> Option<Self> {
            None
        }
        pub fn pointer(&self, _: f32) -> Option<[f32; 2]> {
            None
        }
        pub fn place(&self, _: RawWindowHandle, _: Rect, _: f32, _: bool) {}
        pub fn visibility(&self, _: RawWindowHandle, _: bool) {}
        pub fn register(&mut self, _: Fire) -> bool {
            false
        }
    }
}
