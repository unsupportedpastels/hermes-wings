//! Page half of the native chat's `chat.overlay` area, and its message formats.
//!
//! [`CHAT_OVERLAY_SCRIPT`] defines `window.__wingsChatOverlay` in the plugin host
//! document. The native side sends pane snapshots and activity as scripts, and receives
//! [`OverlayMessage`]s on [`CHAT_OVERLAY_HANDLER`]. No message or draft text ever crosses.

use serde::{Deserialize, Serialize};

use super::script_escape::escape_js_json;

/// Script message handler name used by the overlay module.
pub const CHAT_OVERLAY_HANDLER: &str = "wingsChatOverlay";
/// Element id the overlay module is mounted on.
pub const CHAT_OVERLAY_ROOT_ID: &str = "wings-chat-overlay";
/// Defines `window.__wingsChatOverlay`; load it before plugins register.
pub const CHAT_OVERLAY_SCRIPT: &str = include_str!("assets/chat_overlay.js");

/// Largest space above the composer that overlays can reserve.
pub const MAX_OVERLAY_CLEARANCE_PX: f32 = 120.0;
const MAX_MESSAGE_BYTES: usize = 16 * 1024;
const MAX_REGIONS: usize = 64;
const MAX_PANE_ID_BYTES: usize = 512;

/// Topmost visible composer edge, relative to its pane.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct OverlayComposer {
    pub left: f32,
    pub top: f32,
    pub width: f32,
}

/// One visible chat pane. `left` and `top` are relative to the overlay page.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OverlayPane {
    /// Identity of the stored chat; a new id replaces the element and its contributions.
    pub id: String,
    pub session_id: Option<String>,
    pub busy: bool,
    pub focused: bool,
    pub landing: bool,
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
    pub composer: OverlayComposer,
    pub scrolled_up: bool,
}

/// Everything the overlay page knows about the native chat.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OverlaySnapshot {
    /// Whether the layer is covered or hidden, so nothing in it may take clicks.
    pub paused: bool,
    pub panes: Vec<OverlayPane>,
}

/// Input over the native chat that overlays may react to.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum OverlayActivity {
    Pointer {
        x: f32,
        y: f32,
    },
    Leave,
    Input,
    /// A press on the chat itself while a plugin had the keyboard.
    Press {
        x: f32,
        y: f32,
    },
}

/// Text effect names of the plugin API.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OverlayEffectMode {
    Ripple,
    Scatter,
}

/// A request from the overlay page.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum OverlayMessage {
    Mounted,
    Unmounted,
    /// Whether any contribution uses a pane, and whether any listens to activity.
    Demand {
        used: bool,
        activity: bool,
    },
    Clearance {
        pane: String,
        pixels: f32,
    },
    /// Clickable areas as `[left, top, width, height]` in page pixels.
    Regions {
        regions: Vec<[f32; 4]>,
    },
    FocusComposer {
        pane: String,
    },
    /// Whether the page has keyboard input.
    Keyboard {
        held: bool,
    },
    /// A plugin focused its own element while the chat had the keyboard.
    WantKeyboard,
    /// Nothing in the page needs the keyboard any more.
    ReleaseKeyboard,
    TextEffect {
        pane: String,
        id: u64,
        mode: OverlayEffectMode,
        x: f32,
        y: f32,
        radius: Option<f32>,
        duration_ms: Option<f32>,
    },
    CancelTextEffect {
        id: u64,
    },
}

impl OverlayMessage {
    /// Parses one untrusted page message, refusing oversized or non-finite input.
    pub fn parse(raw: &str) -> Option<Self> {
        if raw.len() > MAX_MESSAGE_BYTES {
            return None;
        }
        let message: Self = serde_json::from_str(raw).ok()?;
        let named = |pane: &String| !pane.is_empty() && pane.len() <= MAX_PANE_ID_BYTES;
        let valid = match &message {
            Self::Clearance { pane, pixels } => named(pane) && pixels.is_finite(),
            Self::Regions { regions } => {
                regions.len() <= MAX_REGIONS
                    && regions
                        .iter()
                        .all(|r| r.iter().all(|v| v.is_finite()) && r[2] > 0.0 && r[3] > 0.0)
            }
            Self::FocusComposer { pane } => named(pane),
            Self::TextEffect {
                pane,
                x,
                y,
                radius,
                duration_ms,
                ..
            } => {
                let positive = |v: &Option<f32>| v.is_none_or(|v| v.is_finite() && v > 0.0);
                named(pane)
                    && x.is_finite()
                    && y.is_finite()
                    && positive(radius)
                    && positive(duration_ms)
            }
            Self::Mounted
            | Self::Unmounted
            | Self::Demand { .. }
            | Self::Keyboard { .. }
            | Self::WantKeyboard
            | Self::ReleaseKeyboard
            | Self::CancelTextEffect { .. } => true,
        };
        valid.then_some(message)
    }
}

/// Script delivering `snapshot` to the page.
pub fn overlay_update_script(snapshot: &OverlaySnapshot) -> Option<String> {
    let json = escape_js_json(snapshot).ok()?;
    Some(format!("window.__wingsChatOverlay?.update({json});"))
}

/// Script delivering `activity` over the pane with id `pane`.
pub fn overlay_activity_script(pane: &str, activity: OverlayActivity) -> Option<String> {
    let (pane, activity) = (escape_js_json(&pane).ok()?, escape_js_json(&activity).ok()?);
    Some(format!(
        "window.__wingsChatOverlay?.activity({pane},{activity});"
    ))
}

#[cfg(test)]
#[path = "chat_overlay_tests.rs"]
mod tests;
