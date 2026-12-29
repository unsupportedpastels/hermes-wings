//! Lazy OS webview host (`WKWebView` on macOS, `WebView2` on Windows, `WebKitGTK` 4.1 on Linux),
//! security policy rules, typed Portal IPC bridge scaffold, and idle eviction.

pub mod accelerators;
pub mod backend;
pub mod bridge;
pub mod challenge_page;
pub mod edit_command;
pub mod embed;
pub mod events;
pub mod guards;
pub mod host;
mod host_bridge;
pub mod hotkey;
pub mod inline_preview_host;
pub mod inline_preview_shell;
pub mod key_repeat;
#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;
pub mod media_server;
pub mod native_window;
pub mod page;
pub mod plugin_overlay;
pub mod policy;
pub mod preview_console;
pub mod preview_host;
pub mod recording;
pub mod stub;
pub mod tray;
#[cfg(target_os = "windows")]
pub mod windows;
#[cfg(all(test, not(target_os = "windows")))]
mod windows;
pub mod wipe;

pub use backend::{BrowserHost, WebViewBackend, new_web_view, new_web_view_with_options};
pub use bridge::{
    BRIDGE_VERSION, BridgeEnvelope, BridgeError, PORTAL_BRIDGE_HANDLER, PORTAL_PARTITION,
    PortalAccent, PortalBridgeFromWeb, PortalBridgeMessage, PortalBridgeToWeb, ResolvedThemeMode,
    ScopeState, ThemeMode, ThemeState, encode_host_message_script,
};
pub use edit_command::EditCommand;
pub use embed::server::youtube_embed_page;
pub use events::{
    BrowserEvent, INLINE_PREVIEW_BRIDGE_HANDLER, INLINE_PREVIEW_PARTITION, LoadRefused,
    MAX_INLINE_BRIDGE_BYTES, MediaPlayback, NavState, WebViewConfig, WebViewInitOptions,
};
pub use guards::{
    backend_available, deny_real_web_view, opt_in_recording_backend, real_web_view_denied,
};
pub use host::{
    BridgeContext, BridgeDispatchAction, DEFAULT_IDLE_TTL, DeferredBridgeOp, HeldWork,
    HostLifecycleState, ReleaseWitness, SecondarySurface, WebViewError, WebViewHandle, WebViewHost,
    bridge_ok_response, execute_deferred_bridge_op,
};
pub use host_bridge::is_settings_async_method;
pub use inline_preview_host::artifact_frame::{
    ArtifactDoc, build_artifact_shell_html, compose_artifact_html,
};
pub use inline_preview_host::media_frame::{
    MediaEvent, MediaPage, build_media_shell_html, speed_script,
};
pub use inline_preview_host::{
    InlinePreviewError, InlinePreviewEvent, InlinePreviewHost, InlinePreviewScope,
    InlineWidgetMount,
};
pub use inline_preview_shell::{
    EmbedFrameSpec, EmbedResizeOrigin, InlinePreviewTheme, IntentAck, build_embed_shell_html,
    build_inline_preview_shell_html, evaluate_intent, frame_size_from_message, intent_script,
    measurement_script, theme_prelude,
};
pub use preview_console::{PREVIEW_CONSOLE_HANDLER, PreviewConsoleMessage};
pub use preview_host::{PreviewPaneEvent, PreviewWebViewHost};
pub use recording::RecordingWebView;
pub use stub::StubWebView;

/// Crate identifier.
pub const CRATE_NAME: &str = "wings-webview";

/// Secondary routes hosted lazily in the OS webview rather than native GPUI.
pub const SECONDARY_SURFACES: &[&str] = &[
    "settings",
    "marketplace",
    "account-billing",
    "onboarding",
    "inbox",
    "routines",
    "library",
    "connectors-mcp",
    "plugins",
    "kanban",
    "local-models",
];

/// Returns the protocol crate backing the webview IPC bridge.
pub fn bridge_protocol() -> &'static str {
    wings_protocol::CRATE_NAME
}

#[cfg(test)]
mod tests {
    use super::{CRATE_NAME, SECONDARY_SURFACES, bridge_protocol};

    #[test]
    fn webview_stub_lists_secondary_surfaces() {
        assert_eq!(CRATE_NAME, "wings-webview");
        assert_eq!(bridge_protocol(), "wings-protocol");
        assert_eq!(SECONDARY_SURFACES.len(), 11);
    }
}
