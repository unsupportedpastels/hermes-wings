//! Core webview state, configuration, and event types.

use std::path::PathBuf;

use crate::policy;

/// Chrome-visible navigation state (address, back/forward, reload/stop,
/// progress). The macOS backend keeps it current through key-value observation
/// of `URL`, `title`, `loading`, `canGoBack`, `canGoForward`, and
/// `estimatedProgress`, emitting [`BrowserEvent::NavStateChanged`] on updates.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NavState {
    pub url: String,
    pub title: String,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub loading: bool,
    /// Load progress from `0.0` to `1.0`.
    pub progress: f64,
}

/// Configuration for creating a webview instance.
#[derive(Clone, Debug, Default)]
pub struct WebViewConfig {
    /// Profile that owns the view; picks the website data store via
    /// [`policy::partition_for_profile`]. `None` selects the default profile.
    pub profile: Option<String>,
}

/// Dedicated script message handler name for sandboxed inline preview webviews.
pub const INLINE_PREVIEW_BRIDGE_HANDLER: &str = "wingsInlinePreview";

/// Hard UTF-8 byte cap for inbound [`INLINE_PREVIEW_BRIDGE_HANDLER`] payloads (8 KiB).
pub const MAX_INLINE_BRIDGE_BYTES: usize = 8 * 1024;

/// Non-persistent partition label used by ephemeral inline preview webviews.
pub const INLINE_PREVIEW_PARTITION: &str = "ephemeral:hermes-inline-preview";

/// Returns `true` when `name` is the dedicated inline preview bridge handler.
pub fn is_inline_preview_handler(name: &str) -> bool {
    name == INLINE_PREVIEW_BRIDGE_HANDLER
}

/// Returns `true` when `url` is an accepted inline preview outer-shell document
/// URL (`""` or `"about:blank"`, ASCII case-insensitive, without trimming or
/// query/fragment suffixes).
pub fn is_inline_preview_source_url(url: &str) -> bool {
    url.is_empty() || url.eq_ignore_ascii_case("about:blank")
}

/// Returns `true` when `url` is strictly `"about:blank"` (ASCII case-insensitive).
pub fn is_inline_preview_blank_url(url: &str) -> bool {
    url.eq_ignore_ascii_case("about:blank")
}

/// Validates a recorded or simulated inbound `wingsInlinePreview` payload.
pub(crate) fn is_inline_preview_message_allowed(
    source_url: &str,
    main_frame: bool,
    payload: &str,
    is_portal: bool,
    handlers: &[String],
) -> bool {
    main_frame
        && !is_portal
        && is_inline_preview_source_url(source_url)
        && !payload.is_empty()
        && payload.len() <= MAX_INLINE_BRIDGE_BYTES
        && !payload.contains('\0')
        && handlers.iter().any(|h| is_inline_preview_handler(h.trim()))
}

/// Returns `true` when a `WKSecurityOrigin` tuple represents an opaque inline
/// preview shell document (`""` or `"about"` protocol, empty host, port `0`).
#[cfg(any(target_os = "macos", test))]
pub(crate) fn is_inline_preview_security_origin(proto: &str, host: &str, port: isize) -> bool {
    (proto.is_empty() || proto.eq_ignore_ascii_case("about")) && host.is_empty() && port == 0
}

/// Classifies a blocked top-level navigation inside an inline preview webview.
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", test))]
pub(crate) fn inline_preview_nav_block_reason(url: &str) -> policy::NavBlock {
    let scheme = url
        .split_once(':')
        .map(|(s, _)| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    match scheme.as_str() {
        "file" | policy::PREVIEW_SCHEME => policy::NavBlock::FileNotAllowed,
        "data" => policy::NavBlock::TopLevelData,
        "http" | "https" if is_loopback_url(url) => policy::NavBlock::LoopbackApi,
        _ => policy::NavBlock::ExternalProtocol,
    }
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", test))]
fn is_loopback_url(raw: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw.trim()) else {
        return false;
    };
    match parsed.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback() || ip.is_unspecified(),
        Some(url::Host::Ipv6(ip)) => {
            ip.is_loopback()
                || ip.is_unspecified()
                || ip
                    .to_ipv4_mapped()
                    .is_some_and(|v4| v4.is_loopback() || v4.is_unspecified())
        }
        Some(url::Host::Domain(domain)) => {
            let trimmed = domain.trim_end_matches('.');
            trimmed.eq_ignore_ascii_case("localhost")
                || trimmed.to_ascii_lowercase().ends_with(".localhost")
        }
        None => false,
    }
}

/// Whether a view is the media player. The player may start without a click inside it, because the
/// user pressed Play in the message, and may fill the screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MediaPlayback {
    #[default]
    Off,
    /// Plays a file from the web.
    Web,
    /// Plays a file served by this app on a loopback address, which Chromium otherwise refuses to
    /// a page that has no address of its own.
    Loopback,
}

impl MediaPlayback {
    /// What the player's own throwaway Chromium is started with.
    pub fn browser_switches(self) -> Option<&'static str> {
        match self {
            Self::Off => None,
            Self::Web => Some("--autoplay-policy=no-user-gesture-required"),
            Self::Loopback => Some(
                "--autoplay-policy=no-user-gesture-required \
                 --disable-features=LocalNetworkAccessChecks",
            ),
        }
    }
}

/// Which corners of a rectangular native webview layer should be rounded.
///
/// Bit values follow visual top/bottom/left/right orientation; use
/// [`Self::to_ca_corner_mask`] when writing Core Animation `CACornerMask`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct CornerMask(u8);

impl CornerMask {
    pub const NONE: Self = Self(0);
    pub const TOP_LEFT: Self = Self(1 << 0);
    pub const TOP_RIGHT: Self = Self(1 << 1);
    pub const BOTTOM_LEFT: Self = Self(1 << 2);
    pub const BOTTOM_RIGHT: Self = Self(1 << 3);
    pub const BOTTOM: Self = Self((1 << 2) | (1 << 3));
    pub const ALL: Self = Self(0b1111);

    /// Returns `true` when no corner is selected.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns `true` when every corner in `other` is set in `self`.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns the raw 4-bit mask (`TL=1, TR=2, BL=4, BR=8`).
    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Converts to a Core Animation `CACornerMask` bitfield for `geometry_flipped`.
    #[must_use]
    pub const fn to_ca_corner_mask(self, geometry_flipped: bool) -> usize {
        const MIN_X_MIN_Y: usize = 1 << 0;
        const MAX_X_MIN_Y: usize = 1 << 1;
        const MIN_X_MAX_Y: usize = 1 << 2;
        const MAX_X_MAX_Y: usize = 1 << 3;
        let (tl, tr, bl, br) = if geometry_flipped {
            (MIN_X_MIN_Y, MAX_X_MIN_Y, MIN_X_MAX_Y, MAX_X_MAX_Y)
        } else {
            (MIN_X_MAX_Y, MAX_X_MAX_Y, MIN_X_MIN_Y, MAX_X_MIN_Y)
        };
        let mut out = 0;
        if self.contains(Self::TOP_LEFT) {
            out |= tl;
        }
        if self.contains(Self::TOP_RIGHT) {
            out |= tr;
        }
        if self.contains(Self::BOTTOM_LEFT) {
            out |= bl;
        }
        if self.contains(Self::BOTTOM_RIGHT) {
            out |= br;
        }
        out
    }
}

/// Optional initialization overrides applied when creating a webview instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebViewInitOptions {
    /// Explicit website data partition overriding [`policy::partition_for_profile`].
    pub partition: Option<String>,
    /// JavaScript sources injected at document start (`forMainFrameOnly: true`).
    pub user_scripts: Vec<String>,
    /// Script message handler names registered on the page content world
    /// (for example `wingsBridge`, `wingsPortalBridge`).
    pub bridge_handlers: Vec<String>,
    /// When `true`, allocate a non-persistent/in-memory website data store
    /// instead of a disk-backed partition.
    pub ephemeral: bool,
    /// When `true`, register the private `hermes-preview:` local file scheme.
    /// Defaults to `true` for compatibility; set `false` for inline previews.
    pub allow_local_file_scheme: bool,
    /// What Wings' own media player may do in this view.
    pub media_playback: MediaPlayback,
}

impl Default for WebViewInitOptions {
    fn default() -> Self {
        Self {
            partition: None,
            user_scripts: Vec::new(),
            bridge_handlers: Vec::new(),
            ephemeral: false,
            allow_local_file_scheme: true,
            media_playback: MediaPlayback::Off,
        }
    }
}

impl WebViewInitOptions {
    /// Returns Portal embed initialization options pinned to
    /// [`crate::bridge::PORTAL_PARTITION`] with `wingsBridge` and
    /// `wingsPortalBridge` handlers registered and `user_script` injected at
    /// document start.
    pub fn portal(user_script: impl Into<String>) -> Self {
        let script = user_script.into();
        Self {
            partition: Some(crate::bridge::PORTAL_PARTITION.to_string()),
            user_scripts: if script.is_empty() {
                Vec::new()
            } else {
                vec![script]
            },
            bridge_handlers: vec![
                crate::bridge::PORTAL_BRIDGE_HANDLER.to_string(),
                crate::embed::PORTAL_EMBED_BRIDGE_HANDLER.to_string(),
            ],
            ephemeral: false,
            allow_local_file_scheme: true,
            media_playback: MediaPlayback::Off,
        }
    }

    /// Returns ephemeral, unprivileged initialization options for a sandboxed
    /// inline preview webview: non-persistent data store, no `hermes-preview:`
    /// local file scheme, no Portal partition or Portal bridge handlers, and
    /// only [`INLINE_PREVIEW_BRIDGE_HANDLER`] registered.
    pub fn inline_preview(user_script: impl Into<String>) -> Self {
        let script = user_script.into();
        Self {
            partition: Some(INLINE_PREVIEW_PARTITION.to_string()),
            user_scripts: if script.is_empty() {
                Vec::new()
            } else {
                vec![script]
            },
            bridge_handlers: vec![INLINE_PREVIEW_BRIDGE_HANDLER.to_string()],
            ephemeral: true,
            allow_local_file_scheme: false,
            media_playback: MediaPlayback::Off,
        }
    }

    /// Returns `true` when these options describe a restricted inline preview
    /// webview (ephemeral, local file scheme disabled, and registering the
    /// dedicated inline preview bridge handler).
    pub fn is_inline_preview(&self) -> bool {
        self.ephemeral
            && !self.allow_local_file_scheme
            && self
                .bridge_handlers
                .iter()
                .any(|h| is_inline_preview_handler(h.trim()))
    }

    /// Resolves the effective website data partition for `config`.
    pub fn resolve_partition(&self, config: &WebViewConfig) -> String {
        self.partition
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                if self.ephemeral {
                    INLINE_PREVIEW_PARTITION.to_string()
                } else {
                    policy::partition_for_profile(config.profile.as_deref())
                }
            })
    }
}

/// Event emitted by a webview backend for chrome updates, logging, and tests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BrowserEvent {
    /// A permission request and its answer ([`policy::is_permission_allowed`]).
    Permission {
        permission: String,
        allowed: bool,
    },
    /// A navigation refused by [`policy::decide_navigation`].
    NavigationBlocked {
        url: String,
        reason: policy::NavBlock,
        kind: policy::NavBlockKind,
    },
    /// A popup / `window.open` refused; `origin` is [`policy::describe_denied_url`].
    PopupDenied {
        origin: String,
    },
    /// A trusted `_blank` click handed to the OS browser.
    OpenedExternally {
        url: String,
    },
    DownloadStarted {
        suggested: String,
    },
    DownloadFinished {
        path: PathBuf,
    },
    DownloadFailed {
        reason: String,
    },
    /// The visible page changed (commit, title, or back/forward state).
    NavStateChanged,
    /// A JSON string payload delivered by a registered bridge message handler.
    BridgeMessage {
        handler: String,
        payload: String,
    },
    /// Asynchronous backend initialization failed (for example WebView2
    /// environment or controller creation) after the host slot was constructed.
    InitFailed {
        /// Human-readable initialization failure reason.
        reason: String,
        /// `true` when the failure indicates the required runtime is missing.
        runtime_missing: bool,
    },
}

/// Why a load was refused before reaching the page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadRefused {
    /// Not an http(s) target or `about:blank`.
    UnsupportedScheme,
    /// A local file that is sensitive or does not resolve.
    FileNotAllowed,
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::BrowserEvent;
    use crate::backend::BrowserHost;
    use crate::events::WebViewConfig;
    use crate::host::{
        HostLifecycleState, SecondarySurface, WebViewError, WebViewHost, missing_backend_error,
    };
    use crate::recording::RecordingWebView;

    #[test]
    fn init_failed_event_records_and_compares_cleanly() {
        let log = Rc::new(RefCell::new(Vec::new()));
        let host = BrowserHost::recording(Rc::clone(&log), Rc::default(), None);
        let ev = BrowserEvent::InitFailed {
            reason: "WebView2 environment creation failed: 0x80070002".into(),
            runtime_missing: true,
        };
        (host.on_event)(&ev);
        assert_eq!(log.borrow().as_slice(), std::slice::from_ref(&ev));
        assert_ne!(
            ev,
            BrowserEvent::InitFailed {
                reason: "WebView2 controller creation failed".into(),
                runtime_missing: false,
            }
        );
    }

    #[test]
    fn runtime_missing_error_maps_windows_and_allows_retry() {
        assert_eq!(missing_backend_error(true), WebViewError::RuntimeMissing);
        assert_eq!(
            missing_backend_error(false),
            WebViewError::UnsupportedPlatform
        );
        let err = WebViewError::RuntimeMissing;
        assert!(err.to_string().contains("WebView2"));
        assert!(std::error::Error::source(&err).is_none());
        assert_ne!(err, WebViewError::UnsupportedPlatform);

        let mut host = WebViewHost::new();
        let res = host.ensure_surface_with(SecondarySurface::Settings, || {
            Err(WebViewError::RuntimeMissing)
        });
        assert_eq!(res, Err(WebViewError::RuntimeMissing));
        assert_eq!(host.view_count(), 0);
        assert!(!host.is_mounted());
        assert_eq!(host.state(), HostLifecycleState::Cold);

        let bhost = BrowserHost::recording(Rc::default(), Rc::default(), None);
        let rec = RecordingWebView::new(&WebViewConfig::default(), bhost);
        let handle = host
            .ensure_surface_with(SecondarySurface::Settings, || Ok((Box::new(rec), None)))
            .expect("retry after RuntimeMissing succeeds");
        assert_eq!(handle.generation(), 1);
        assert_eq!(host.view_count(), 1);
        assert_eq!(host.state(), HostLifecycleState::Warming);
    }

    #[test]
    fn corner_mask_maps_to_core_animation_in_both_orientations() {
        use super::CornerMask;
        assert!(CornerMask::NONE.is_empty());
        assert_eq!(CornerMask::NONE.to_ca_corner_mask(false), 0);
        assert_eq!(CornerMask::ALL.to_ca_corner_mask(false), 0b1111);
        assert_eq!(CornerMask::ALL.to_ca_corner_mask(true), 0b1111);
        // Unflipped AppKit coordinates: minY is bottom, maxY is top.
        assert_eq!(CornerMask::BOTTOM_LEFT.to_ca_corner_mask(false), 1 << 0);
        assert_eq!(CornerMask::BOTTOM_RIGHT.to_ca_corner_mask(false), 1 << 1);
        assert_eq!(CornerMask::TOP_LEFT.to_ca_corner_mask(false), 1 << 2);
        assert_eq!(CornerMask::TOP_RIGHT.to_ca_corner_mask(false), 1 << 3);
        assert_eq!(CornerMask::BOTTOM.to_ca_corner_mask(false), 0b0011);
        // Flipped layer coordinates: minY is top, maxY is bottom.
        assert_eq!(CornerMask::TOP_LEFT.to_ca_corner_mask(true), 1 << 0);
        assert_eq!(CornerMask::TOP_RIGHT.to_ca_corner_mask(true), 1 << 1);
        assert_eq!(CornerMask::BOTTOM_LEFT.to_ca_corner_mask(true), 1 << 2);
        assert_eq!(CornerMask::BOTTOM_RIGHT.to_ca_corner_mask(true), 1 << 3);
        assert_eq!(CornerMask::BOTTOM.to_ca_corner_mask(true), 0b1100);
    }
}
