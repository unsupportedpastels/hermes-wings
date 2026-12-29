//! Lazy `127.0.0.1:0` Portal embed loopback server, strict HTTP isolation
//! guards, single-use WebSocket ticket store, transport-agnostic upstream
//! trait, and `AtDocumentStart` `window.hermesDesktop` bootstrap generator.
//!
//! All upstream HTTP/WebSocket traffic is delegated through [`PortalUpstream`]
//! (implemented outside `wings-webview`) so this crate never dials upstream
//! hosts directly and never exposes long-lived credentials to the webview.

pub mod bot_screen_page;
pub mod chat_overlay;
mod css;
pub(crate) mod http;
pub mod plugin_host;
pub mod plugin_source;
pub(crate) mod scope;
pub mod script;
mod script_agent;
mod script_escape;
mod script_find;
mod script_inbox;
pub mod script_keys;
mod script_lean;
mod script_leave;
mod script_library;
mod script_native;
mod script_plugins;
mod script_quiet;
mod script_roster;
mod script_settings;
mod script_setup;
mod script_stubs;
pub mod server;
pub mod tickets;
pub mod upstream;
mod ws_proxy;

#[cfg(test)]
mod script_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod upstream_tests;

use std::fmt;
use std::path::PathBuf;

use serde_json::{Value, json};

use crate::bridge::{
    BridgePlatform, EmbedMode, PortalAccent, ResolvedThemeMode, ThemeMode, ThemeState,
};

pub use bot_screen_page::{
    BOT_SCREEN_CSS, BOT_SCREEN_CSS_PATH, BOT_SCREEN_JS, BOT_SCREEN_JS_PATH, BOT_SCREEN_PATH,
    BotScreenQuery, build_bot_screen_csp, discover_rfb_module, is_valid_rfb_filename,
    parse_bot_screen_query, render_bot_screen_html,
};
pub use chat_overlay::{
    CHAT_OVERLAY_HANDLER, CHAT_OVERLAY_ROOT_ID, CHAT_OVERLAY_SCRIPT, OverlayActivity,
    OverlayComposer, OverlayEffectMode, OverlayMessage, OverlayPane, OverlaySnapshot,
    overlay_activity_script, overlay_update_script,
};
pub use css::hides_setting;
pub use http::{EXPERIMENTS_EVALUATE_PATH, is_experiments_evaluate_path};
pub use plugin_host::{
    PLUGIN_HOST_HANDLER, PLUGIN_HOST_PATH, PluginHostBoot, PluginHostView, plugin_host_boot_script,
    plugin_host_options, plugin_host_overlay_options, start_plugin_host_server,
};
pub use plugin_source::{
    DEFAULT_MAX_PLUGIN_TICKETS, PLUGIN_SOURCE_MAX_BYTES, PLUGIN_SOURCE_PATH, PLUGIN_TICKET_HEADER,
    PluginSourceEntry, PluginSourceTicketStore,
};
pub use scope::WsTunnelSet;
pub use script::{
    CHROME_HIDING_CSS, PORTAL_EMBED_BRIDGE_HANDLER, build_at_document_start_script,
    build_chrome_hiding_css, escape_js_json, escape_js_string,
};
pub use script_find::FindText;
pub use script_setup::SetupPage;
pub use server::{
    MAX_TRANSFER_API_BODY_BYTES, PortalEmbedServer, PortalLoopbackServer, SharedLoopbackServer,
    build_csp_header, compute_inline_prepaint_hash, content_type_for_path,
    max_api_body_bytes_for_path, verify_webapp_markers,
};
pub use tickets::{
    DEFAULT_MAX_TICKETS, DEFAULT_TICKET_TTL, GATEWAY_TICKET_PROTOCOL_PREFIX,
    PLUGIN_TICKET_PROTOCOL_PREFIX, TICKET_BYTE_LEN, WsSocketKind, WsTicket, WsTicketError,
    WsTicketStore, WsTicketTarget, extract_ticket_from_protocol_header,
};
pub use upstream::{
    PortalUpstream, RecordedUpstreamCall, RecordingUpstream, UpstreamError, UpstreamRequest,
    UpstreamResponse, UpstreamWsTicket, WsFrame, WsTunnelHandle, WsUpstreamRequest,
    validate_external_url,
};

/// Errors produced while configuring, starting, or scripting the Portal embed.
#[derive(Debug)]
pub enum EmbedError {
    /// Underlying filesystem or loopback socket I/O error.
    Io(std::io::Error),
    /// Configured `webapp_root` does not exist or is not a directory.
    InvalidWebappRoot(PathBuf),
    /// Required Portal bundle markers (`.hermes-product`, `hermes-build.json`) are missing.
    MissingBuildMarkers(PathBuf),
    /// Failed to serialize non-secret bootstrap metadata to JSON.
    Serialization(serde_json::Error),
}

impl fmt::Display for EmbedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "portal embed I/O error: {err}"),
            Self::InvalidWebappRoot(path) => {
                write!(
                    f,
                    "portal webapp root is not a directory: {}",
                    path.display()
                )
            }
            Self::MissingBuildMarkers(path) => {
                write!(
                    f,
                    "portal webapp root is missing .hermes-product or hermes-build.json: {}",
                    path.display()
                )
            }
            Self::Serialization(err) => write!(f, "portal embed bootstrap serialization: {err}"),
        }
    }
}

impl std::error::Error for EmbedError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Serialization(err) => Some(err),
            Self::InvalidWebappRoot(_) | Self::MissingBuildMarkers(_) => None,
        }
    }
}

impl From<std::io::Error> for EmbedError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<serde_json::Error> for EmbedError {
    fn from(err: serde_json::Error) -> Self {
        Self::Serialization(err)
    }
}

/// Non-secret configuration for the lazy Portal embed server and bootstrap script.
///
/// Never store bearer tokens, session tokens, cookies, API keys, or passwords
/// in this struct; all authenticated upstream traffic goes through
/// [`PortalUpstream`].
#[derive(Clone, Debug, PartialEq)]
pub struct PortalEmbedConfig {
    /// Directory containing the built `dist-webapp` static bundle.
    pub webapp_root: PathBuf,
    /// Active theme state hydrated into the pre-paint boot palette.
    pub theme: ThemeState,
    /// Active Portal accent color synchronized from GPUI.
    pub accent: PortalAccent,
    /// Active profile identifier (non-secret metadata).
    pub profile: String,
    /// Active chat session identifier, if any (non-secret metadata).
    pub session_id: Option<String>,
    /// Initial secondary HashRouter route (for example `"/settings"`).
    pub initial_route: String,
    /// Shared UI preferences snapshot exposed synchronously on
    /// `window.hermesDesktop.uiPreferences.snapshot` to prevent theme/shell
    /// flashes across ephemeral-port `localStorage` resets.
    pub ui_preferences_snapshot: Value,
    /// Opaque connection identifier (non-secret metadata).
    pub connection_id: String,
    /// Non-secret display URL for the active gateway.
    pub gateway_display_url: String,
    /// Whether local model management is enabled for the active connection.
    pub local_models_enabled: bool,
    /// Integration mode (`Shim` for Option A, `Native` for Option B).
    pub embed_mode: EmbedMode,
    /// Host platform identifier exposed to the Portal bundle.
    pub platform: BridgePlatform,
    /// The window transparency the host can show, which decides if Settings offers it.
    pub window_support: crate::native_window::WindowSupport,
    /// Host application version string.
    pub app_version: String,
    /// Words of the find bar.
    pub find_text: FindText,
    /// Optional persisted desktop plugin enable/disable decisions hydrated into
    /// `localStorage["hermes.desktop.pluginDecisions.v2"]` at document start.
    pub plugin_decisions: Option<Value>,
    /// When `true`, [`PortalLoopbackServer::ensure_started`] refuses to serve a
    /// `webapp_root` missing `.hermes-product` or `hermes-build.json`.
    pub require_build_markers: bool,
    /// What the page is told about provider setup, and with it which window it takes itself for.
    pub setup: SetupPage,
}

impl PortalEmbedConfig {
    /// Creates a minimal non-secret configuration for `webapp_root`.
    pub fn new(webapp_root: PathBuf) -> Self {
        Self {
            webapp_root,
            theme: ThemeState {
                mode: ThemeMode::Dark,
                resolved_mode: ResolvedThemeMode::Dark,
                skin: "portal".to_string(),
                accent: PortalAccent::Blue,
                chrome_bg: "#111111".to_string(),
                page_bg: "#111111".to_string(),
            },
            accent: PortalAccent::Blue,
            profile: "default".to_string(),
            session_id: None,
            initial_route: "/settings".to_string(),
            ui_preferences_snapshot: json!({}),
            connection_id: "local".to_string(),
            gateway_display_url: String::new(),
            local_models_enabled: true,
            embed_mode: EmbedMode::Shim,
            platform: current_bridge_platform(),
            window_support: crate::native_window::support(),
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            find_text: FindText::default(),
            plugin_decisions: None,
            require_build_markers: false,
            setup: SetupPage::Off,
        }
    }

    /// Builds the loopback launch URL for this config without embedding secrets.
    ///
    pub fn launch_url(&self, origin: &str) -> String {
        let base = origin.trim_end_matches('/');
        let route = normalize_route(&self.initial_route);
        let kind = self.setup.window_kind();
        format!("{base}/index.html?shell=redesign&{kind}#{route}")
    }
}

pub(crate) fn current_bridge_platform() -> BridgePlatform {
    if cfg!(target_os = "macos") {
        BridgePlatform::Darwin
    } else if cfg!(target_os = "windows") {
        BridgePlatform::Win32
    } else {
        BridgePlatform::Linux
    }
}

pub(crate) fn normalize_route(raw: &str) -> String {
    let trimmed = raw.trim().trim_start_matches('#');
    if trimmed.is_empty() {
        "/settings".to_string()
    } else if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{trimmed}")
    }
}

const B64_STD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const B64_URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

pub(crate) fn encode_base64_std(input: &[u8]) -> String {
    encode_base64(input, B64_STD, true)
}

pub(crate) fn encode_base64_url_nopad(input: &[u8]) -> String {
    encode_base64(input, B64_URL, false)
}

fn encode_base64(input: &[u8], alphabet: &[u8; 64], pad: bool) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let (chunks, remainder) = input.as_chunks::<3>();
    for chunk in chunks {
        let n = (u32::from(chunk[0]) << 16) | (u32::from(chunk[1]) << 8) | u32::from(chunk[2]);
        out.push(char::from(alphabet[((n >> 18) & 0x3f) as usize]));
        out.push(char::from(alphabet[((n >> 12) & 0x3f) as usize]));
        out.push(char::from(alphabet[((n >> 6) & 0x3f) as usize]));
        out.push(char::from(alphabet[(n & 0x3f) as usize]));
    }
    match remainder {
        [a] => {
            let n = u32::from(*a) << 16;
            out.push(char::from(alphabet[((n >> 18) & 0x3f) as usize]));
            out.push(char::from(alphabet[((n >> 12) & 0x3f) as usize]));
            if pad {
                out.push('=');
                out.push('=');
            }
        }
        [a, b] => {
            let n = (u32::from(*a) << 16) | (u32::from(*b) << 8);
            out.push(char::from(alphabet[((n >> 18) & 0x3f) as usize]));
            out.push(char::from(alphabet[((n >> 12) & 0x3f) as usize]));
            out.push(char::from(alphabet[((n >> 6) & 0x3f) as usize]));
            if pad {
                out.push('=');
            }
        }
        _ => {}
    }
    out
}

#[cfg(test)]
mod default_config_tests {
    use super::PortalEmbedConfig;
    use std::path::PathBuf;

    #[test]
    fn default_config_enables_local_models_and_keeps_secondary_query() {
        let mut cfg = PortalEmbedConfig::new(PathBuf::from("unused"));
        assert!(cfg.local_models_enabled);
        assert_eq!(
            cfg.launch_url("http://127.0.0.1:41000"),
            "http://127.0.0.1:41000/index.html?shell=redesign&win=secondary#/settings"
        );
        cfg.initial_route = "/onboarding".to_string();
        assert_eq!(
            cfg.launch_url("http://127.0.0.1:41000"),
            "http://127.0.0.1:41000/index.html?shell=redesign&win=secondary#/onboarding"
        );
        cfg.initial_route = "/move-to-cloud".to_string();
        assert_eq!(
            cfg.launch_url("http://127.0.0.1:41000"),
            "http://127.0.0.1:41000/index.html?shell=redesign&win=secondary#/move-to-cloud"
        );
    }
}

#[cfg(test)]
mod compat_28e866a_tests {
    use std::fs;
    use std::io::{Read, Write};
    // wings:loopback-only
    use std::net::TcpStream;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::Arc;
    use std::time::Duration;

    use serde_json::json;
    use sha2::{Digest, Sha256};

    use super::http::{canonical_proxy_request_header, reason_phrase};
    use super::server::lock_preferred_port_range;
    use super::{
        CHROME_HIDING_CSS, EmbedError, PortalEmbedConfig, PortalLoopbackServer, RecordingUpstream,
        UpstreamResponse, build_at_document_start_script, build_chrome_hiding_css,
        build_csp_header, compute_inline_prepaint_hash, content_type_for_path, encode_base64_std,
        verify_webapp_markers,
    };

    fn find_node() -> Option<&'static str> {
        [
            "node",
            "/usr/bin/node",
            "/opt/homebrew/bin/node",
            "/usr/local/bin/node",
        ]
        .into_iter()
        .find(|bin| {
            Command::new(bin)
                .arg("--version")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        })
    }

    #[test]
    fn canonical_proxy_request_header_allows_safe_and_drops_sensitive_or_hop_by_hop() {
        for (raw, want) in [
            ("Content-Type", Some("content-type")),
            ("Accept", Some("accept")),
            ("Accept-Language", Some("accept-language")),
            ("Cache-Control", Some("cache-control")),
            ("If-None-Match", Some("if-none-match")),
            ("If-Modified-Since", Some("if-modified-since")),
            ("Range", Some("range")),
            ("X-Requested-With", Some("x-requested-with")),
            ("Cookie", None),
            ("Authorization", None),
            ("Proxy-Authorization", None),
            ("X-Hermes-Session-Token", None),
            ("Host", None),
            ("Origin", None),
            ("Referer", None),
            ("Content-Length", None),
            ("Transfer-Encoding", None),
            ("Connection", None),
            ("Keep-Alive", None),
            ("TE", None),
            ("Trailer", None),
            ("Upgrade", None),
            ("Proxy-Connection", None),
            ("Sec-Fetch-Site", None),
            ("X-Custom-Unknown", None),
        ] {
            assert_eq!(canonical_proxy_request_header(raw), want, "{raw}");
        }
        assert_eq!(reason_phrase(206), "Partial Content");
        assert_eq!(reason_phrase(416), "Range Not Satisfiable");
    }

    #[test]
    fn webapp_28e866a_mime_extensions_markers_and_prepaint_hash() {
        for (ext, expected) in [
            ("avif", "image/avif"),
            ("css", "text/css; charset=utf-8"),
            ("html", "text/html; charset=utf-8"),
            ("jpg", "image/jpeg"),
            ("js", "text/javascript; charset=utf-8"),
            ("json", "application/json; charset=utf-8"),
            ("png", "image/png"),
            ("svg", "image/svg+xml"),
            ("ttf", "font/ttf"),
            ("txt", "text/plain; charset=utf-8"),
            ("webp", "image/webp"),
            ("woff", "font/woff"),
            ("woff2", "font/woff2"),
        ] {
            let name = format!("assets/item.{ext}");
            assert_eq!(content_type_for_path(Path::new(&name)), expected, "{ext}");
        }

        let script_body = "// boot — paint\ndocument.documentElement.style.setProperty('--hermes-boot-background','#111111');";
        let html = format!(
            "<!doctype html><html><head><script>{script_body}</script>\
             <style>html[data-hermes-boot-paint]:not([data-hermes-mode]):not([data-hermes-glass]) body{{background-color:var(--hermes-boot-background)}}</style>\
             <script type=\"module\" crossorigin src=\"./assets/index.js\"></script></head><body></body></html>"
        );
        let hash = compute_inline_prepaint_hash(&html).expect("prepaint hash");
        assert_eq!(
            hash,
            encode_base64_std(&Sha256::digest(script_body.as_bytes()))
        );
        let csp = build_csp_header(41_937, Some(&hash));
        assert!(csp.contains(&format!("'sha256-{hash}'")));
        assert!(csp.contains("style-src 'self' 'unsafe-inline'"));

        let base = std::env::temp_dir().join(format!(
            "wings-markers-28e866a-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let root = base.join("dist");
        let outside = base.join("outside");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("build.json"), b"{}").unwrap();
        fs::write(
            root.join(".hermes-product"),
            b"hermes-frontend-product-v1\n",
        )
        .unwrap();
        assert!(matches!(
            verify_webapp_markers(&root),
            Err(EmbedError::MissingBuildMarkers(_))
        ));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside.join("build.json"), root.join("hermes-build.json"))
                .unwrap();
            assert!(matches!(
                verify_webapp_markers(&root),
                Err(EmbedError::MissingBuildMarkers(_))
            ));
            fs::remove_file(root.join("hermes-build.json")).unwrap();
        }
        fs::write(
            root.join("hermes-build.json"),
            br#"{"schema":1,"product":"webapp"}"#,
        )
        .unwrap();
        assert!(verify_webapp_markers(&root).is_ok());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn css_clears_plugin_page_and_boot_paint_and_script_forwards_autopredict() {
        assert_eq!(build_chrome_hiding_css(), CHROME_HIDING_CSS);
        for needle in [
            "--window-controls-right:0px!important;",
            "[data-tree-group][data-zone-page][data-window-top]:not([data-zone-header])::before",
            "[data-plugin-page]{padding-block-start:0!important;}",
            "html[data-wings-boot-paint]:not([data-hermes-glass]) body{background-color:var(--hermes-boot-background);}",
        ] {
            assert!(CHROME_HIDING_CSS.contains(needle), "missing {needle}");
        }

        let Some(node) = find_node() else {
            return;
        };
        let mut cfg = PortalEmbedConfig::new(PathBuf::from("unused"));
        cfg.theme.skin = "noir".into();
        cfg.theme.page_bg = "#141418".into();
        cfg.theme.chrome_bg = "#0c0c10".into();
        cfg.ui_preferences_snapshot = json!({
            "hermes.desktop.composerAutopredict.v1": "true"
        });
        let script = build_at_document_start_script(&cfg).unwrap();
        let tmp = std::env::temp_dir().join(format!(
            "wings-28e866a-vm-{}-{}.js",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        fs::write(&tmp, script.as_bytes()).unwrap();
        let harness = r###"
"use strict";
const a = require("node:assert/strict"), fs = require("node:fs"), vm = require("node:vm");
const KEY = "hermes.desktop.composerAutopredict.v1";
const attrs = Object.create(null), props = Object.create(null), storage = Object.create(null);
const posted = [], prefEvents = [];
let readReply = { exists: true, revision: 2, values: { "hermes-desktop-theme-v2": "noir" } };
const ctx = {
  console, Date, Math, JSON, Object, Array, String, Number, Boolean, Error, TypeError,
  Promise, Set, Map, isFinite, setTimeout, clearTimeout,
  document: {
    readyState: "complete", title: "Hermes",
    documentElement: {
      style: {
        backgroundColor: "", colorScheme: "",
        setProperty(k, v) { props[k] = String(v); },
      },
      setAttribute(k, v) { attrs[k] = String(v); },
      getAttribute(k) { return Object.prototype.hasOwnProperty.call(attrs, k) ? attrs[k] : null; },
      removeAttribute(k) { delete attrs[k]; },
      appendChild() {},
    },
    head: { appendChild() {} }, body: { focus() {} },
    getElementById: () => null,
    createElement: (tag) => ({ tagName: tag, id: "", textContent: "" }),
    addEventListener() {},
  },
  localStorage: {
    setItem(k, v) { storage[k] = String(v); },
    getItem(k) { return Object.prototype.hasOwnProperty.call(storage, k) ? storage[k] : null; },
  },
  location: { hash: "#/settings", search: "?shell=redesign&win=secondary", href: "http://127.0.0.1:41937/index.html#/settings" },
  history: { state: null, pushState() {}, replaceState() {} },
  addEventListener() {}, removeEventListener() {},
};
ctx.window = ctx;
ctx.webkit = { messageHandlers: { wingsBridge: { postMessage(raw) {
  const m = JSON.parse(raw), p = m.payload || {};
  posted.push(m);
  if (m.type === "guest.bridge" && p.method === "uiPreferences.write") {
    ctx.__wingsRecv({ type: "host.bridgeResponse", payload: { id: p.id, ok: true, payload: { ok: true } } });
  } else if (m.type === "guest.bridge" && p.method === "uiPreferences.read") {
    ctx.__wingsRecv({ type: "host.bridgeResponse", payload: { id: p.id, ok: true, payload: readReply } });
  }
}}}};
vm.runInNewContext(fs.readFileSync(process.argv[1], "utf8"), ctx, { filename: "compat.js" });
(async () => {
  const d = ctx.window.hermesDesktop;
  a.equal(storage["hermes-boot-background"], "#141418");
  a.equal(storage["hermes-boot-color-scheme"], "dark");
  a.equal(props["--hermes-boot-background"], "#141418");
  a.equal(ctx.document.documentElement.style.backgroundColor, "#141418");
  a.equal(attrs["data-hermes-boot-paint"], "");
  a.equal(attrs["data-wings-boot-paint"], "");
  // Pre-apply host.themeChanged updates boot background and keeps data-wings-boot-paint armed.
  ctx.__wingsRecv({ type: "host.themeChanged", payload: { mode: "dark", resolvedMode: "dark", skin: "mono", accent: "blue", pageBg: "#18181c", chromeBg: "#101014" } });
  a.equal(props["--hermes-boot-background"], "#18181c");
  a.equal(attrs["data-wings-boot-paint"], "");
  // applyTheme() retires data-wings-boot-paint via setTitleBarTheme -> guest.themeReported.
  d.setTitleBarTheme({ background: "#09090c", foreground: "#ffffff" });
  a.equal(attrs["data-wings-boot-paint"], undefined);
  // Later host.themeChanged updates --hermes-boot-background without re-arming data-wings-boot-paint.
  ctx.__wingsRecv({ type: "host.themeChanged", payload: { mode: "light", resolvedMode: "light", skin: "portal", accent: "blue", pageBg: "#f5f5f5", chromeBg: "#eeeeee" } });
  a.equal(props["--hermes-boot-background"], "#f5f5f5");
  a.equal(storage["hermes-boot-background"], "#f5f5f5");
  a.equal(attrs["data-wings-boot-paint"], undefined);
  // composerAutopredict snapshot, write forwarding, seed preservation, theme preservation, host sync, reset.
  a.equal(d.uiPreferences.snapshot.values[KEY], "true");
  d.uiPreferences.onChanged((s) => prefEvents.push(s.values[KEY]));
  const off = await d.uiPreferences.write({ values: { [KEY]: "false" } });
  a.equal(off.values[KEY], "false");
  // Fallback uiPreferences.read omitting KEY preserves previous seeded/written value.
  a.equal((await d.uiPreferences.read()).values[KEY], "false");
  a.equal(d.uiPreferences.snapshot.values[KEY], "false");
  const writes = () => posted.filter((m) => m.type === "guest.bridge" && m.payload.method === "uiPreferences.write");
  a.deepEqual(writes()[0].payload.args[0], { values: { [KEY]: "false" } });
  const seeded = await d.uiPreferences.write({ seed: true, values: { [KEY]: "true" } });
  a.equal(seeded.values[KEY], "false");
  ctx.__wingsRecv({ type: "host.accentChanged", payload: { accent: "violet" } });
  a.equal(d.uiPreferences.snapshot.values[KEY], "false");
  ctx.__wingsRecv({ type: "host.uiPreferencesChanged", payload: { snapshot: { exists: true, revision: 12, values: { [KEY]: "true" } } } });
  a.equal(d.uiPreferences.snapshot.values[KEY], "true");
  a.equal(prefEvents[prefEvents.length - 1], "true");
  a.equal((await d.uiPreferences.read()).values[KEY], "true");
  readReply = { exists: true, revision: 13, values: { [KEY]: "false" } };
  a.equal((await d.uiPreferences.read()).values[KEY], "false");
  readReply = { exists: true, revision: 14, values: { [KEY]: null } };
  a.equal(KEY in (await d.uiPreferences.read()).values, false);
  await d.uiPreferences.write({ values: { [KEY]: "true" } });
  const cleared = await d.uiPreferences.write({ values: { [KEY]: null } });
  a.equal(KEY in cleared.values, false);
  readReply = { exists: true, revision: 15, values: { "hermes-desktop-theme-v2": "noir" } };
  a.equal(KEY in (await d.uiPreferences.read()).values, false);
  // 4 optional 28e866ada7 keys remain omitted so embed_bridge_contract.rs's 96-key set stays exact.
  for (const k of ["relayOwnerId", "setArchiveUndoShortcutActive", "onUndoShortcut", "takeCrashRecoveryNotices"]) {
    a.equal(k in d, false, k);
    a.equal(d[k], undefined, k);
  }
  a.equal(d.relayOwnerId?.(), undefined);
  a.equal(d.setArchiveUndoShortcutActive?.(true), undefined);
  a.equal(d.onUndoShortcut?.(() => {}), undefined);
  a.equal(d.takeCrashRecoveryNotices?.(), undefined);
  process.stdout.write("COMPAT_28E866A_OK\n");
})().catch((e) => { console.error(e); process.exit(1); });
"###;
        let out = Command::new(node)
            .args(["-e", harness])
            .arg(&tmp)
            .output()
            .expect("spawn node");
        let _ = fs::remove_file(&tmp);
        assert!(
            out.status.success(),
            "compat harness failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(String::from_utf8_lossy(&out.stdout).contains("COMPAT_28E866A_OK"));
    }

    #[test]
    fn loopback_api_route_returns_404_even_with_upstream() {
        let _lock = lock_preferred_port_range();
        let root = std::env::temp_dir().join(format!(
            "wings-proxy-hdrs-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("index.html"), b"<html></html>").unwrap();
        let upstream = Arc::new(RecordingUpstream::new().with_default_api_response(
            UpstreamResponse {
                status: 206,
                headers: vec![("content-type".into(), "application/octet-stream".into())],
                body: b"hi".to_vec(),
            },
        ));
        let cfg = PortalEmbedConfig::new(root.clone());
        let server =
            PortalLoopbackServer::start_with_upstream(&cfg, Some(Arc::clone(&upstream) as _))
                .unwrap();
        let addr = server.addr().unwrap();
        let port = addr.port();
        let req = format!(
            "GET /api/blob HTTP/1.1\r\n\
             Host: 127.0.0.1:{port}\r\n\
             Origin: http://127.0.0.1:{port}\r\n\
             Connection: close\r\n\r\n"
        );
        // wings:loopback-only
        let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
        stream.write_all(req.as_bytes()).unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).unwrap();
        let text = String::from_utf8(raw).unwrap();
        assert!(text.starts_with("HTTP/1.1 404 Not Found\r\n"), "{text}");
        assert!(text.ends_with(r#"{"error":"not_found"}"#), "{text}");
        assert!(upstream.calls().is_empty());
        drop(server);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn secondary_prefixes_and_cloud_logout_errors_match_contract() {
        let Some(node) = find_node() else {
            return;
        };
        let mut cfg = PortalEmbedConfig::new(PathBuf::from("unused"));
        cfg.initial_route = "/onboarding".to_string();
        let script = build_at_document_start_script(&cfg).unwrap();
        let tmp = std::env::temp_dir().join(format!(
            "wings-prefix-logout-{}-{}.js",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        fs::write(&tmp, script.as_bytes()).unwrap();
        let harness = r###"
"use strict";
const a = require("node:assert/strict"), fs = require("node:fs"), vm = require("node:vm");
const plain = (v) => JSON.parse(JSON.stringify(v));
const posted = [], pushed = [], byId = Object.create(null);
let nextLogout = { ok: true, payload: null };
const ctx = {
  console, Date, Math, JSON, Object, Array, String, Number, Boolean, Error, TypeError,
  Promise, Set, Map, isFinite, setTimeout, clearTimeout,
  document: {
    readyState: "complete", title: "Hermes",
    documentElement: { style: {}, setAttribute() {}, getAttribute: () => null, removeAttribute() {}, appendChild(el) { if (el.id) byId[el.id] = el; } },
    head: { appendChild(el) { if (el.id) byId[el.id] = el; } }, body: { focus() {} },
    getElementById: (id) => byId[id] || null,
    createElement: (tag) => ({ tagName: tag, id: "", textContent: "" }),
    addEventListener() {},
  },
  location: { hash: "#/settings", search: "?shell=redesign&win=secondary", href: "http://127.0.0.1:41937/index.html#/settings" },
  history: { state: null, pushState(_s, _t, u) { pushed.push(u); }, replaceState() {} },
  addEventListener() {}, removeEventListener() {},
};
ctx.window = ctx;
ctx.webkit = { messageHandlers: { wingsBridge: { postMessage(raw) {
  const m = JSON.parse(raw), p = m.payload || {};
  posted.push(m);
  if (m.type === "guest.bridge" && p.method === "cloud.logout") {
    ctx.__wingsRecv({ type: "host.bridgeResponse", payload: Object.assign({ id: p.id }, nextLogout) });
  }
}}}};
vm.runInNewContext(fs.readFileSync(process.argv[1], "utf8"), ctx, { filename: "prefix.js" });
(async () => {
  a.ok(byId["wings-embed-chrome-hide"], "chrome-hide injected even for /onboarding");
  ctx.history.pushState(null, "", "#/move-to-cloud?cloudAgent=a1");
  a.deepEqual(pushed, ["#/move-to-cloud?cloudAgent=a1"]);
  a.equal(posted.filter((m) => m.type === "guest.routeChanged").slice(-1)[0].payload.path, "/move-to-cloud");
  ctx.history.pushState(null, "", "#/onboarding");
  a.deepEqual(pushed, ["#/move-to-cloud?cloudAgent=a1"]);
  const nav = posted.filter((m) => m.type === "guest.navigateToChatSession").slice(-1)[0];
  a.equal(nav.payload.sessionId, "onboarding");
  const d = ctx.window.hermesDesktop;
  nextLogout = { ok: true, payload: { ok: true, portalBaseUrl: "https://p.example", signedIn: false } };
  a.deepEqual(plain(await d.cloud.logout()), { ok: true, portalBaseUrl: "https://p.example", signedIn: false });
  nextLogout = { ok: true, payload: { ok: false, error: "unsupported_in_native_embed" } };
  a.deepEqual(plain(await d.cloud.logout()), { ok: false, portalBaseUrl: "", signedIn: false, error: "unsupported_in_native_embed" });
  nextLogout = { ok: true, payload: { ok: false, error: "disk" } };
  a.deepEqual(plain(await d.cloud.logout()), { ok: false, portalBaseUrl: "", signedIn: false, error: "disk" });
  nextLogout = { ok: true, payload: null };
  a.deepEqual(plain(await d.cloud.logout()), { ok: false, portalBaseUrl: "", signedIn: false, error: "cloud_logout_failed" });
  nextLogout = { ok: false, error: { code: "err", message: "boom" } };
  a.deepEqual(plain(await d.cloud.logout()), { ok: false, portalBaseUrl: "", signedIn: false, error: "boom" });
  process.stdout.write("PREFIX_LOGOUT_OK\n");
})().catch((e) => { console.error(e); process.exit(1); });
"###;
        let out = Command::new(node)
            .args(["-e", harness])
            .arg(&tmp)
            .output()
            .expect("spawn node");
        let _ = fs::remove_file(&tmp);
        assert!(
            out.status.success(),
            "prefix/logout harness failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(String::from_utf8_lossy(&out.stdout).contains("PREFIX_LOGOUT_OK"));
    }
}
