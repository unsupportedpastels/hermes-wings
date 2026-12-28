//! Which window of another app sits under Wings (Desktop `electron/window-below.ts`).
//!
//! Names, titles and positions only, never pixels. macOS shows other apps' titles only with the
//! Screen Recording permission; this uses a grant that exists and never asks for one.

use serde_json::{Value, json};

#[cfg(target_os = "linux")]
#[path = "window_below_linux.rs"]
mod imp;
#[cfg(target_os = "macos")]
#[path = "window_below_macos.rs"]
mod imp;
#[cfg(windows)]
#[path = "window_below_windows.rs"]
mod imp;
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod imp {
    pub(super) fn list(_: u32) -> Result<super::Listing, String> {
        Err("Could not enumerate windows on this system.".to_owned())
    }
}

const TITLES_HIDDEN: &str = "Window titles are hidden: macOS reveals other apps\u{2019} titles \
    only with the Screen Recording permission, which Hermes does not request for this.";

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Bounds {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

impl Bounds {
    fn overlaps(&self, other: &Self) -> bool {
        self.x < other.x + other.width
            && other.x < self.x + self.width
            && self.y < other.y + other.height
            && other.y < self.y + self.height
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
struct OpenWindow {
    app: String,
    title: String,
    id: u64,
    pid: u32,
    bounds: Bounds,
}

/// Every window on screen, front to back.
#[derive(Debug, Default)]
struct Listing {
    windows: Vec<OpenWindow>,
    /// Where Wings is, when `windows` leaves it out because the order is not a stacking order.
    own: Option<Bounds>,
    titles_hidden: bool,
}

fn platform() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    }
}

/// The window behind ours and the front one, or why neither could be read. This may wait on the
/// system, so call it off the main thread.
pub fn read() -> Value {
    let pid = std::process::id();
    match imp::list(pid) {
        Ok(listing) => answer(&listing, pid),
        Err(error) => json!({"error": error, "platform": platform()}),
    }
}

fn answer(listing: &Listing, pid: u32) -> Value {
    let windows = &listing.windows;
    let at = windows.iter().position(|w| w.pid == pid);
    let own = listing.own.or_else(|| at.map(|i| windows[i].bounds));
    let mut others = windows.iter().filter(|w| w.pid != pid);
    let front = others.next();
    let behind = &windows[at.map_or(0, |i| i + 1)..];
    let below = own.and_then(|own| {
        behind
            .iter()
            .find(|w| w.pid != pid && w.bounds.overlaps(&own))
    });
    let mut out = json!({
        "frontmost": front.map(|w| json!({"app": w.app, "title": w.title})),
        "platform": platform(),
        "window": below.map(|w| json!({
            "app": w.app, "id": w.id, "title": w.title,
            "bounds": {"x": w.bounds.x, "y": w.bounds.y,
                "width": w.bounds.width, "height": w.bounds.height},
        })),
    });
    if listing.titles_hidden {
        out["note"] = json!(TITLES_HIDDEN);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(app: &str, pid: u32, x: f64) -> OpenWindow {
        OpenWindow {
            app: app.into(),
            title: format!("{app} title"),
            id: u64::from(pid),
            pid,
            bounds: Bounds {
                x,
                y: 0.0,
                width: 100.0,
                height: 100.0,
            },
        }
    }

    #[test]
    fn the_window_below_is_behind_ours_and_overlaps_it() {
        let listing = Listing {
            windows: vec![
                window("Front", 1, 0.0),
                window("Wings", 7, 0.0),
                window("Elsewhere", 2, 500.0),
                window("Under", 3, 50.0),
            ],
            ..Default::default()
        };
        let got = answer(&listing, 7);
        assert_eq!(got["window"]["app"], "Under");
        assert_eq!(got["frontmost"]["app"], "Front");
        assert_eq!(got["window"]["bounds"]["x"], 50.0);

        let alone = Listing {
            windows: vec![window("Wings", 7, 0.0)],
            titles_hidden: true,
            ..Default::default()
        };
        let got = answer(&alone, 7);
        assert!(got["window"].is_null() && got["frontmost"].is_null());
        assert_eq!(got["note"], TITLES_HIDDEN);
    }
}
