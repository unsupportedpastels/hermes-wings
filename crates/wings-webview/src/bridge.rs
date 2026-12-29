//! Typed two-way bridge between GPUI and the Portal page (`docs/architecture/webview-embed-spec.md`).
//!
//! No secrets may cross this bridge, only opaque identifiers, display URLs and proxied payloads.

use serde::de;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use std::fmt;

/// Current JSON bridge envelope version.
pub const BRIDGE_VERSION: u32 = 1;
/// Persistent partition of the Portal bundle, apart from untrusted `persist:hermes-preview*`.
pub const PORTAL_PARTITION: &str = "persist:wings-portal";

/// Script message handler name registered on the Portal webview.
pub const PORTAL_BRIDGE_HANDLER: &str = "wingsBridge";

/// Structured error returned on a failed bridge response envelope.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeError {
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

/// Versioned wire envelope matching the Portal embed bridge specification.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum BridgeEnvelope {
    Evt {
        v: u32,
        #[serde(rename = "type")]
        msg_type: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        payload: Option<Value>,
    },
    Req {
        v: u32,
        id: String,
        #[serde(rename = "type")]
        msg_type: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        payload: Option<Value>,
    },
    Res {
        v: u32,
        id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        payload: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<BridgeError>,
    },
}

/// User-selected theme preference.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    Light,
    Dark,
    System,
}

/// Resolved effective appearance mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResolvedThemeMode {
    Light,
    Dark,
}

/// Portal accent color identifiers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PortalAccent {
    /// Default Portal blue preset.
    Blue,
    /// Violet preset.
    Violet,
    /// Pink preset.
    Pink,
    /// Red preset.
    Red,
    /// Orange preset.
    Orange,
    /// Yellow preset.
    Yellow,
    /// Green preset.
    Green,
    /// Cyan preset.
    Cyan,
    /// Custom sRGB accent serialized as lowercase `#rrggbb`.
    Custom([u8; 3]),
}

impl Serialize for PortalAccent {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Blue => serializer.serialize_str("blue"),
            Self::Violet => serializer.serialize_str("violet"),
            Self::Pink => serializer.serialize_str("pink"),
            Self::Red => serializer.serialize_str("red"),
            Self::Orange => serializer.serialize_str("orange"),
            Self::Yellow => serializer.serialize_str("yellow"),
            Self::Green => serializer.serialize_str("green"),
            Self::Cyan => serializer.serialize_str("cyan"),
            Self::Custom([r, g, b]) => {
                serializer.collect_str(&format_args!("#{r:02x}{g:02x}{b:02x}"))
            }
        }
    }
}

impl<'de> Deserialize<'de> for PortalAccent {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct AccentVisitor;
        impl de::Visitor<'_> for AccentVisitor {
            type Value = PortalAccent;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a lowercase Portal accent preset or strict #rrggbb hex string")
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                let parsed = match v {
                    "blue" => Some(PortalAccent::Blue),
                    "violet" => Some(PortalAccent::Violet),
                    "pink" => Some(PortalAccent::Pink),
                    "red" => Some(PortalAccent::Red),
                    "orange" => Some(PortalAccent::Orange),
                    "yellow" => Some(PortalAccent::Yellow),
                    "green" => Some(PortalAccent::Green),
                    "cyan" => Some(PortalAccent::Cyan),
                    _ => parse_custom_accent_hex(v),
                };
                parsed.ok_or_else(|| E::custom("expected Portal accent preset or #rrggbb"))
            }
        }
        deserializer.deserialize_str(AccentVisitor)
    }
}

fn parse_custom_accent_hex(raw: &str) -> Option<PortalAccent> {
    let b = raw.as_bytes();
    if b.len() != 7 || b[0] != b'#' || !b[1..].iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let r = u8::from_str_radix(&raw[1..3], 16).ok()?;
    let g = u8::from_str_radix(&raw[3..5], 16).ok()?;
    let bl = u8::from_str_radix(&raw[5..7], 16).ok()?;
    Some(PortalAccent::Custom([r, g, bl]))
}

/// Theme state synchronized from GPUI to the embedded Portal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThemeState {
    pub mode: ThemeMode,
    pub resolved_mode: ResolvedThemeMode,
    pub skin: String,
    pub accent: PortalAccent,
    pub chrome_bg: String,
    pub page_bg: String,
}

/// Active connection/profile/session scope (non-secret metadata only).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScopeState {
    pub connection_id: String,
    pub profile: String,
    pub active_session_id: Option<String>,
    pub active_cwd: Option<String>,
    pub gateway_display_url: String,
    pub auth_generation: u64,
}

/// Embed integration mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EmbedMode {
    Shim,
    Native,
}

/// Host platform identifier exposed in `host.init`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BridgePlatform {
    Darwin,
    Win32,
    Linux,
}

/// Runtime capability flags sent in `host.init`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostFlags {
    pub local_models_enabled: bool,
    pub embed_mode: EmbedMode,
    pub platform: BridgePlatform,
    pub app_version: String,
}

/// Typography preferences synchronized to the Portal guest.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FontConfig {
    pub chosen_family: Option<String>,
    pub chat_text_scale: f64,
    pub ui_scale_percent: u32,
}

/// Why host visibility changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VisibilityReason {
    Shown,
    Hidden,
    Occluded,
}

/// Focus-entry direction when GPUI moves focus into the webview.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FocusDirection {
    First,
    Last,
    Restore,
}

/// Why a saved connection entry changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConnectionChangeReason {
    Saved,
    Updated,
    Removed,
}

/// How the guest requested closing the secondary surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CloseSource {
    Escape,
    Back,
    CloseButton,
}

/// Direction when Tab/Shift-Tab exits the webview focus boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FocusExitDirection {
    Next,
    Prev,
}

/// Toast severity forwarded from the guest to GPUI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToastKind {
    Info,
    Success,
    Warning,
    Error,
}

/// Payload for `host.openWorkspace` and `guest.openWorkspace` bridge messages.
///
/// Carries only non-secret workspace metadata (`workspaceId`, optional `title`,
/// `surface`, `profile`, `connectionId`, `route`, and `start`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceOpenSpec {
    pub workspace_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<bool>,
}

/// Typed message sent from the GPUI host to the embedded Portal webview.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload")]
pub enum PortalBridgeToWeb {
    #[serde(rename = "host.init", rename_all = "camelCase")]
    Init {
        route: String,
        theme: ThemeState,
        ui_preferences: Value,
        scope: Box<ScopeState>,
        flags: HostFlags,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fonts: Option<FontConfig>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plugin_decisions: Option<Value>,
    },
    #[serde(rename = "host.navigate", rename_all = "camelCase")]
    Navigate {
        to: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replace: Option<bool>,
    },
    #[serde(rename = "host.themeChanged")]
    ThemeChanged(ThemeState),
    #[serde(rename = "host.accentChanged", rename_all = "camelCase")]
    AccentChanged { accent: PortalAccent },
    #[serde(rename = "host.scopeChanged")]
    ScopeChanged(ScopeState),
    #[serde(rename = "host.authRotated", rename_all = "camelCase")]
    AuthRotated {
        connection_id: String,
        auth_generation: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signed_out: Option<bool>,
    },
    #[serde(rename = "host.fontConfig")]
    FontConfig(FontConfig),
    #[serde(rename = "host.uiPreferencesChanged", rename_all = "camelCase")]
    UiPreferencesChanged { snapshot: Value },
    #[serde(rename = "host.connectionsChanged", rename_all = "camelCase")]
    ConnectionsChanged {
        connection_id: String,
        reason: ConnectionChangeReason,
    },
    #[serde(rename = "host.nativeEvent")]
    NativeEvent { name: String, detail: Value },
    #[serde(rename = "host.defaultProfileChanged")]
    DefaultProfileChanged { route: Value, change: String },
    #[serde(rename = "host.visibilityChanged", rename_all = "camelCase")]
    VisibilityChanged {
        visible: bool,
        reason: VisibilityReason,
    },
    #[serde(rename = "host.focus", rename_all = "camelCase")]
    Focus { direction: FocusDirection },
    #[serde(rename = "host.queryDirty", rename_all = "camelCase")]
    QueryDirty { id: String },
    #[serde(rename = "host.prepareEvict", rename_all = "camelCase")]
    PrepareEvict { id: String },
    #[serde(rename = "host.ping", rename_all = "camelCase")]
    Ping { id: String, seq: u64, ts: u64 },
    #[serde(rename = "host.apiResponse", rename_all = "camelCase")]
    ApiResponse {
        id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<BridgeError>,
    },
    #[serde(rename = "host.bridgeResponse", rename_all = "camelCase")]
    BridgeResponse {
        id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        payload: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<BridgeError>,
    },
    /// Notifies the guest that a watched plugin preview file or directory changed.
    #[serde(rename = "host.previewFileChanged", rename_all = "camelCase")]
    PreviewFileChanged {
        id: String,
        path: String,
        url: String,
    },
    /// Notifies the guest that a plugin's folder-access grants changed.
    #[serde(rename = "host.pluginFilesChanged", rename_all = "camelCase")]
    PluginFilesChanged {
        /// Identifier of the plugin whose folder grants changed.
        plugin_id: String,
    },
    /// Delivers a user-confirmed deep-link JSON object payload to the guest.
    #[serde(rename = "host.deepLink")]
    DeepLink {
        /// Serialized deep-link action object (`{ kind, name, params }`).
        #[serde(flatten)]
        payload: Value,
    },
    /// Invokes a plugin-registered status-bar or titlebar item in the guest.
    #[serde(rename = "host.pluginInvoke", rename_all = "camelCase")]
    PluginInvoke {
        /// Identifier of the owning plugin.
        plugin_id: String,
        /// Identifier of the contributed item to invoke.
        item_id: String,
    },
    /// Requests the guest Portal to open a workspace tab or tool panel.
    #[serde(rename = "host.openWorkspace")]
    OpenWorkspace(WorkspaceOpenSpec),
    /// Requests the guest Portal to reveal an existing contributed pane.
    #[serde(rename = "host.revealPane", rename_all = "camelCase")]
    RevealPane { pane_id: String },
}

/// Typed message sent from the embedded Portal webview to the GPUI host.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload")]
pub enum PortalBridgeFromWeb {
    #[serde(rename = "guest.ready", rename_all = "camelCase")]
    Ready {
        boot_ms: u64,
        route: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_hash: Option<String>,
    },
    #[serde(rename = "guest.routeChanged", rename_all = "camelCase")]
    RouteChanged {
        path: String,
        search: String,
        view: String,
        title: String,
    },
    #[serde(rename = "guest.navigateToChatSession", rename_all = "camelCase")]
    NavigateToChat {
        session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        connection_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inbox_read: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        watch: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        new_window: Option<bool>,
    },
    #[serde(rename = "guest.closeRequested", rename_all = "camelCase")]
    CloseRequested { source: CloseSource },
    #[serde(rename = "guest.escapeUnhandled")]
    Escape {},
    #[serde(rename = "guest.focusExited", rename_all = "camelCase")]
    FocusExited { direction: FocusExitDirection },
    #[serde(rename = "guest.openExternal", rename_all = "camelCase")]
    OpenExternal { id: String, url: String },
    #[serde(rename = "guest.dirtyStateChanged", rename_all = "camelCase")]
    Dirty {
        dirty: bool,
        #[serde(default)]
        reasons: Vec<String>,
    },
    #[serde(rename = "guest.resize", rename_all = "camelCase")]
    Resize {
        content_width: f64,
        content_height: f64,
    },
    #[serde(rename = "guest.themeReported", rename_all = "camelCase")]
    ThemeReported {
        mode: ThemeMode,
        rendered_mode: ResolvedThemeMode,
        chrome_bg: String,
    },
    #[serde(rename = "guest.toast", rename_all = "camelCase")]
    Toast {
        kind: ToastKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
    },
    #[serde(rename = "guest.api", rename_all = "camelCase")]
    ApiRequest {
        id: String,
        request: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        upload_ticket: Option<String>,
    },
    #[serde(rename = "guest.bridge", rename_all = "camelCase")]
    BridgeCall {
        id: String,
        method: String,
        #[serde(default)]
        args: Vec<Value>,
    },
    #[serde(rename = "guest.mintWsTicket", rename_all = "camelCase")]
    MintWsTicket {
        id: String,
        socket: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        connection_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plugin_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    #[serde(rename = "guest.clipboard", rename_all = "camelCase")]
    Clipboard {
        id: String,
        op: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
    #[serde(rename = "guest.dialog", rename_all = "camelCase")]
    Dialog {
        id: String,
        op: String,
        #[serde(default)]
        options: Value,
    },
    #[serde(rename = "guest.notify", rename_all = "camelCase")]
    Notify {
        id: String,
        #[serde(flatten)]
        payload: Value,
    },
    /// Requests the host to open a plugin workspace pane.
    #[serde(rename = "guest.openWorkspace", rename_all = "camelCase")]
    OpenWorkspace {
        id: String,
        #[serde(flatten)]
        spec: WorkspaceOpenSpec,
    },
    /// Requests the host to reveal a contributed pane.
    #[serde(rename = "guest.revealPane", rename_all = "camelCase")]
    RevealPane { id: String, pane_id: String },
    /// Reports the guest Portal's bounded plugin chrome contribution snapshot.
    #[serde(rename = "guest.pluginChromeSnapshot", rename_all = "camelCase")]
    PluginChromeSnapshot {
        #[serde(default)]
        nav_items: Vec<Value>,
        #[serde(default)]
        titlebar_tools: Vec<Value>,
        #[serde(default)]
        status_items: Vec<Value>,
    },
}

/// Union wrapper for either direction of the typed Portal bridge protocol.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PortalBridgeMessage {
    ToWeb(Box<PortalBridgeToWeb>),
    FromWeb(PortalBridgeFromWeb),
}

fn escape_js_line_separators(input: &str) -> String {
    input
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// Encodes an outbound message as a `window.__wingsRecv(...)` JavaScript call,
/// escaping U+2028 and U+2029 line separators so the JSON literal is always
/// valid JavaScript source.
///
/// When the serialized JSON contains `"__proto__"`, wraps a double-encoded
/// JSON string literal in `JSON.parse(...)` so `"__proto__"` keys stay plain
/// own data properties instead of invoking the object-literal `[[Prototype]]`
/// setter (`serde_json::to_string` never unicode-escapes ASCII, so any
/// `"__proto__"` key appears verbatim). Other messages keep the direct JSON
/// argument form expected by existing caller test parsers.
pub fn encode_host_message_script(msg: &PortalBridgeToWeb) -> Result<String, serde_json::Error> {
    let raw = serde_json::to_string(msg)?;
    if raw.contains("\"__proto__\"") {
        let js_str = escape_js_line_separators(&serde_json::to_string(&raw)?);
        Ok(format!(
            "window.__wingsRecv&&window.__wingsRecv(JSON.parse({js_str}))"
        ))
    } else {
        let escaped = escape_js_line_separators(&raw);
        Ok(format!("window.__wingsRecv&&window.__wingsRecv({escaped})"))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BRIDGE_VERSION, BridgeEnvelope, PortalAccent, PortalBridgeFromWeb, PortalBridgeMessage,
        PortalBridgeToWeb, ResolvedThemeMode, ScopeState, ThemeMode, ThemeState,
        encode_host_message_script,
    };

    #[test]
    fn host_and_guest_messages_round_trip_json() {
        let to_web = PortalBridgeToWeb::ThemeChanged(ThemeState {
            mode: ThemeMode::System,
            resolved_mode: ResolvedThemeMode::Dark,
            skin: "default".into(),
            accent: PortalAccent::Violet,
            chrome_bg: "var(--chrome)".into(),
            page_bg: "var(--page)".into(),
        });
        let encoded = serde_json::to_string(&to_web).unwrap();
        let decoded: PortalBridgeToWeb = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, to_web);

        let scope = PortalBridgeToWeb::ScopeChanged(ScopeState {
            connection_id: "conn-1".into(),
            profile: "default".into(),
            active_session_id: Some("sess-1".into()),
            active_cwd: None,
            gateway_display_url: "http://127.0.0.1:8787".into(),
            auth_generation: 3,
        });
        let wrapped = PortalBridgeMessage::ToWeb(Box::new(scope.clone()));
        assert_eq!(
            serde_json::from_str::<PortalBridgeMessage>(&serde_json::to_string(&wrapped).unwrap())
                .unwrap(),
            PortalBridgeMessage::ToWeb(Box::new(scope))
        );

        let from_web = PortalBridgeFromWeb::Dirty {
            dirty: true,
            reasons: vec!["unsaved settings".into()],
        };
        assert_eq!(
            serde_json::from_str::<PortalBridgeFromWeb>(&serde_json::to_string(&from_web).unwrap())
                .unwrap(),
            from_web
        );

        let api_req = PortalBridgeFromWeb::ApiRequest {
            id: "req-1".into(),
            request: serde_json::json!({ "method": "GET", "path": "/api/health" }),
            upload_ticket: None,
        };
        assert_eq!(
            serde_json::from_str::<PortalBridgeFromWeb>(&serde_json::to_string(&api_req).unwrap())
                .unwrap(),
            api_req
        );

        let api_res = PortalBridgeToWeb::ApiResponse {
            id: "req-1".into(),
            ok: true,
            body: Some(serde_json::json!({ "ok": true })),
            error: None,
        };
        assert_eq!(
            serde_json::from_str::<PortalBridgeToWeb>(&serde_json::to_string(&api_res).unwrap())
                .unwrap(),
            api_res
        );
    }

    #[test]
    fn encode_script_escapes_unicode_line_separators_and_envelope_round_trips() {
        let msg = PortalBridgeToWeb::Navigate {
            to: "/settings\u{2028}\u{2029}".into(),
            replace: Some(true),
        };
        let script = encode_host_message_script(&msg).unwrap();
        assert!(!script.contains('\u{2028}'));
        assert!(!script.contains('\u{2029}'));
        assert!(script.contains("\\u2028"));
        assert!(script.contains("\\u2029"));

        let env = BridgeEnvelope::Evt {
            v: BRIDGE_VERSION,
            msg_type: "guest.ready".into(),
            payload: Some(serde_json::json!({ "bootMs": 42, "route": "/settings" })),
        };
        let back: BridgeEnvelope =
            serde_json::from_str(&serde_json::to_string(&env).unwrap()).unwrap();
        assert_eq!(back, env);
    }

    #[test]
    fn guest_bridge_and_host_response_variants_round_trip() {
        let cases = vec![
            PortalBridgeFromWeb::BridgeCall {
                id: "wreq-1".into(),
                method: "getConnection".into(),
                args: vec![serde_json::json!("primary-agent"), serde_json::json!({})],
            },
            PortalBridgeFromWeb::MintWsTicket {
                id: "wreq-2".into(),
                socket: "gateway".into(),
                connection_id: Some("local".into()),
                profile: Some("primary-agent".into()),
                plugin_id: None,
                path: None,
            },
            PortalBridgeFromWeb::Clipboard {
                id: "wreq-3".into(),
                op: "writeText".into(),
                text: Some("hi".into()),
            },
            PortalBridgeFromWeb::Dialog {
                id: "wreq-4".into(),
                op: "openDir".into(),
                options: serde_json::json!({ "path": "tmp" }),
            },
            PortalBridgeFromWeb::Notify {
                id: "wreq-5".into(),
                payload: serde_json::json!({ "title": "Done", "body": "Ready" }),
            },
        ];
        for msg in cases {
            let wire = serde_json::to_string(&msg).unwrap();
            let back: PortalBridgeFromWeb = serde_json::from_str(&wire).unwrap();
            assert_eq!(back, msg);
        }

        let notify_envelope = serde_json::json!({
            "v": BRIDGE_VERSION,
            "kind": "req",
            "id": "wreq-5",
            "type": "guest.notify",
            "payload": { "id": "wreq-5", "title": "Done", "body": "Ready" }
        })
        .to_string();
        assert!(matches!(
            serde_json::from_str::<PortalBridgeFromWeb>(&notify_envelope).unwrap(),
            PortalBridgeFromWeb::Notify { ref id, .. } if id == "wreq-5"
        ));

        let resp = PortalBridgeToWeb::BridgeResponse {
            id: "wreq-1".into(),
            ok: true,
            payload: Some(serde_json::json!({ "ok": true })),
            error: None,
        };
        let encoded = serde_json::to_string(&resp).unwrap();
        assert_eq!(
            serde_json::from_str::<PortalBridgeToWeb>(&encoded).unwrap(),
            resp
        );
    }

    #[test]
    fn encode_script_preserves_proto_as_own_data_property() {
        let body: serde_json::Value = serde_json::from_str(
            r#"{"__proto__":{"polluted":true},"nested":{"\u005f\u005fproto\u005f\u005f":{"x":1}},"sep":"a\u2028b\u2029c\"\\"}"#,
        )
        .unwrap();
        let msg = PortalBridgeToWeb::ApiResponse {
            id: "proto-1".into(),
            ok: true,
            body: Some(body),
            error: None,
        };
        let script = encode_host_message_script(&msg).unwrap();
        assert!(!script.contains('\u{2028}') && !script.contains('\u{2029}'));
        let inner = script
            .strip_prefix("window.__wingsRecv&&window.__wingsRecv(JSON.parse(")
            .and_then(|s| s.strip_suffix("))"))
            .unwrap();
        let decoded_json: String = serde_json::from_str(inner).unwrap();
        let round_trip: PortalBridgeToWeb = serde_json::from_str(&decoded_json).unwrap();
        assert_eq!(round_trip, msg);

        if let Ok(mut child) = std::process::Command::new("node")
            .args([
                "-e",
                r#"
const a = require("node:assert/strict"), fs = require("node:fs"), vm = require("node:vm");
const src = fs.readFileSync(0, "utf8");
let got = null;
const ctx = { JSON, Object };
ctx.window = { __wingsRecv(v) { got = v; } };
vm.runInNewContext(src, ctx);
const b = got.payload.body;
a.equal(Object.getPrototypeOf(b), ctx.Object.prototype);
a.equal(b.polluted, undefined);
a.equal(({}).polluted, undefined);
a.equal(Object.prototype.hasOwnProperty.call(b, "__proto__"), true);
const d = Object.getOwnPropertyDescriptor(b, "__proto__");
a.equal(d.enumerable, true);
a.equal(d.value.polluted, true);
a.equal(Object.getPrototypeOf(b.nested), ctx.Object.prototype);
a.equal(Object.prototype.hasOwnProperty.call(b.nested, "__proto__"), true);
a.equal(b.nested.x, undefined);
a.equal(b.sep, "a\u2028b\u2029c\"\\");
"#,
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
        {
            use std::io::Write;
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(script.as_bytes()).unwrap();
            }
            let out = child.wait_with_output().unwrap();
            assert!(
                out.status.success(),
                "node check failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
}
