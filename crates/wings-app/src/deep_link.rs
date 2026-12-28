//! Inbound `hermes://` and `hermes-dev://` deep-link validation, bounded queue,
//! and workspace window dispatch.
//!
//! Deep links arriving from macOS `Application::on_open_urls`, cold-launch CLI
//! arguments, or single-instance handoffs are normalized, validated, logged
//! solely through `crate::runtime::redact_display_url`, and either focus/open
//! the workspace window or enter [`PendingDeepLinks`] for explicit user
//! confirmation. Plugins are never auto-installed here.

use std::collections::{BTreeMap, VecDeque};

use crate::bridge_ops_plugin_install::{
    DeepLinkAction, DeepLinkScheme, PluginInstallLegacyHint, parse_plugin_install_deep_link,
};
use crate::secondary_fallback::NAV_RETRY_PREFIX;
use crate::upstream::bridge_ops::themes::has_ctrl;
use gpui::{App, Global};
use serde_json::Value;

#[path = "deep_link_modal.rs"]
pub(crate) mod modal;

/// Maximum number of URLs accepted from a single argument list or OS batch.
pub const MAX_DEEP_LINK_BATCH: usize = 16;

/// Maximum number of pending plugin deep links retained in [`PendingDeepLinks`].
pub const MAX_PENDING_DEEP_LINKS: usize = 16;

/// Maximum number of user-confirmed deep-link payloads retained in [`ConfirmedDeepLinks`].
pub const MAX_CONFIRMED_DEEP_LINKS: usize = 16;

/// Maximum accepted raw deep-link length in UTF-8 bytes (matches
/// [`crate::bridge_ops_plugin_install::MAX_DEEP_LINK_BYTES`]).
pub const MAX_DEEP_LINK_BYTES: usize = crate::bridge_ops_plugin_install::MAX_DEEP_LINK_BYTES;

const HERMES_DEV_SCHEME: &str = "hermes-dev://";
const SKILL_INSTALL_ROUTE: &str = "/capabilities?tab=skills";
const CONNECTIONS_DONE_ROUTE: &str = "/connections";
const MCP_INSTALL_ROUTE: &str = "/connections?tab=connectors";
const BLUEPRINT_ROUTE: &str = "/cron";
// Mirrors `SECONDARY_PREFIXES` in `crates/wings-webview/src/embed/script.rs`.
const SECONDARY_PREFIXES: &str = "/settings /capabilities /connections /messaging /artifacts /inbox \
    /cron /profiles /agents /command-center /starmap /webhooks /session-import /design-system \
    /kanban /move-to-cloud";

/// Classified routing outcome for an inbound deep link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeepLinkKind {
    /// Focuses or opens the workspace window without queuing a payload.
    Launch,
    /// Normalized `plugin/install` URI awaiting explicit user confirmation.
    PluginInstall(String),
    /// Normalized legacy `plugin-agent` URI awaiting explicit user confirmation.
    PluginAgent(String),
    /// Normalized legacy `plugin-desktop` URI awaiting explicit user confirmation.
    PluginDesktop(String),
    /// Normalized `skill/install` URI (routes to Skills; never auto-installs).
    SkillInstall(String),
    /// Normalized `blueprint/<name>` URI (routes to Routines; never auto-runs).
    Blueprint(String),
    /// Normalized `connections/done` URI (routes to Connections; never mutates rows).
    ConnectionsDone(String),
    /// Normalized `mcp/install` URI (routes to Connectors; never auto-installs).
    McpInstall(String),
    /// Validated embedded secondary route from `hermes://open/<path>`.
    OpenRoute(String),
    /// Invalid, oversized, or unrecognized URI; safely ignored.
    Ignore,
}

impl DeepLinkKind {
    /// Returns the safe embedded secondary route for routable deep-link variants.
    pub fn secondary_route(&self) -> Option<&str> {
        match self {
            Self::SkillInstall(_) => Some(SKILL_INSTALL_ROUTE),
            Self::Blueprint(_) => Some(BLUEPRINT_ROUTE),
            Self::ConnectionsDone(_) => Some(CONNECTIONS_DONE_ROUTE),
            Self::McpInstall(_) => Some(MCP_INSTALL_ROUTE),
            Self::OpenRoute(route) => Some(route.as_str()),
            Self::Launch
            | Self::PluginInstall(_)
            | Self::PluginAgent(_)
            | Self::PluginDesktop(_)
            | Self::Ignore => None,
        }
    }
}

/// Bounded FIFO queue of validated plugin deep-link URIs awaiting UI delivery.
///
/// Capacity is capped at [`MAX_PENDING_DEEP_LINKS`]. When full, [`Self::push`]
/// drops the oldest entry before appending the newest one so repeated launches
/// cannot grow memory unboundedly and the newest request is preserved.
#[derive(Debug, Default)]
pub struct PendingDeepLinks {
    urls: VecDeque<String>,
}

impl Global for PendingDeepLinks {}

impl PendingDeepLinks {
    /// Appends a validated deep-link URI, dropping the oldest queued entry when
    /// already at [`MAX_PENDING_DEEP_LINKS`].
    pub fn push(&mut self, url: String) {
        if self.urls.len() >= MAX_PENDING_DEEP_LINKS {
            self.urls.pop_front();
        }
        self.urls.push_back(url);
    }

    /// Removes and returns all queued deep-link URIs in FIFO order.
    pub fn drain_all(&mut self) -> Vec<String> {
        self.urls.drain(..).collect()
    }

    /// Returns the number of queued deep-link URIs.
    pub fn len(&self) -> usize {
        self.urls.len()
    }

    /// Returns `true` when no deep-link URIs are queued.
    pub fn is_empty(&self) -> bool {
        self.urls.is_empty()
    }
}

/// Bounded FIFO queue of user-approved deep-link bridge payloads awaiting
/// renderer readiness (`signalDeepLinkReady`).
///
/// Capacity is capped at [`MAX_CONFIRMED_DEEP_LINKS`]. When full, [`Self::push`]
/// drops the oldest entry before appending the newest one.
#[derive(Debug, Default)]
pub struct ConfirmedDeepLinks {
    payloads: VecDeque<(Option<gpui::WindowId>, Value)>,
}

impl Global for ConfirmedDeepLinks {}

impl ConfirmedDeepLinks {
    /// Appends a user-approved bridge payload, dropping the oldest queued entry
    /// when already at [`MAX_CONFIRMED_DEEP_LINKS`].
    pub fn push(&mut self, payload: Value) {
        self.push_for(None, payload);
    }

    /// Removes and returns all queued bridge payloads in FIFO order.
    pub fn drain_all(&mut self) -> Vec<Value> {
        self.payloads.drain(..).map(|(_, value)| value).collect()
    }

    /// Returns the number of queued confirmed bridge payloads.
    pub fn len(&self) -> usize {
        self.payloads.len()
    }

    /// Returns `true` when no confirmed bridge payloads are queued.
    pub fn is_empty(&self) -> bool {
        self.payloads.is_empty()
    }
}

/// Lowercases a leading ASCII `hermes://` or `hermes-dev://` scheme prefix in
/// place without altering authority, path, query, or fragment case.
pub fn normalize_hermes_scheme(raw: &mut String) {
    for scheme in [crate::HERMES_DEEP_LINK_SCHEME, HERMES_DEV_SCHEME] {
        if raw
            .get(..scheme.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(scheme))
        {
            raw.replace_range(..scheme.len(), scheme);
            return;
        }
    }
}

fn is_supported_deep_link_with_dev(raw: &str, allow_dev: bool) -> bool {
    raw.len() <= MAX_DEEP_LINK_BYTES && crate::is_valid_deep_link_with_dev(raw, allow_dev)
}

fn is_supported_deep_link(raw: &str) -> bool {
    is_supported_deep_link_with_dev(raw, cfg!(debug_assertions))
}

/// Extracts up to [`MAX_DEEP_LINK_BATCH`] valid, scheme-normalized deep links
/// from `args`, skipping non-matching, oversized, whitespace, or control-char
/// entries.
///
/// Callers passing a full process `argv` should skip `argv[0]` first.
pub fn extract_deep_links(args: &[String]) -> Vec<String> {
    args.iter()
        .filter(|arg| is_supported_deep_link(arg))
        .take(MAX_DEEP_LINK_BATCH)
        .map(|arg| {
            let mut normalized = arg.clone();
            normalize_hermes_scheme(&mut normalized);
            normalized
        })
        .collect()
}

fn has_encoded_traversal(s: &str) -> bool {
    let low = s.to_ascii_lowercase();
    "%2e%2e %2e. .%2e %5c %00 %252e %255c %2500"
        .split(' ')
        .any(|p| low.contains(p))
}
fn percent_decode(input: &str, plus: bool) -> Option<String> {
    let (b, mut out, mut i) = (input.as_bytes(), Vec::with_capacity(input.len()), 0);
    let nib = |j| b.get(j).and_then(|&x| (x as char).to_digit(16));
    while i < b.len() {
        let (byte, step) = if b[i] == b'+' && plus {
            (b' ', 1)
        } else if b[i] == b'%' {
            (((nib(i + 1)? << 4) | nib(i + 2)?) as u8, 3)
        } else {
            (b[i], 1)
        };
        out.push(byte);
        i += step;
    }
    String::from_utf8(out).ok()
}
fn is_safe_slug(s: &str, max: usize) -> bool {
    let ok = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-');
    (1..=max).contains(&s.len())
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && !s.ends_with('.')
        && !s.contains("..")
        && s.bytes().all(ok)
}
fn is_safe_slug_path(s: &str, max: usize) -> bool {
    (1..=max).contains(&s.len())
        && !s.starts_with('/')
        && !s.ends_with('/')
        && !s.contains("//")
        && s.split('/').all(|seg| is_safe_slug(seg, max))
}
fn is_secondary_path(path: &str) -> bool {
    SECONDARY_PREFIXES
        .split(' ')
        .any(|p| path == p || path.strip_prefix(p).is_some_and(|r| r.starts_with('/')))
}
fn is_http_scheme(sc: &str) -> bool {
    sc.eq_ignore_ascii_case("http") || sc.eq_ignore_ascii_case("https")
}
fn is_disallowed_scheme(v: &str) -> bool {
    let t = v.trim();
    if t.starts_with("//") {
        return true;
    }
    if let Some((sc, rest)) = t.split_once("://") {
        return !is_http_scheme(sc) || rest.is_empty() || rest.starts_with('/');
    }
    let low = t.to_ascii_lowercase();
    "javascript: data: vbscript: file: blob: about: ftp: ws: wss: mailto: tel: view-source: filesystem:"
        .split(' ').any(|p| low.starts_with(p))
}
fn is_safe_query_value(raw: &str, dec: &str) -> bool {
    let bad = |s: &str| {
        s.contains(['\\', '\0'])
            || s.contains("..")
            || has_encoded_traversal(s)
            || is_disallowed_scheme(s)
    };
    if has_ctrl(dec) || bad(raw) || bad(dec) {
        return false;
    }
    match dec.split_once("://") {
        Some((sc, r)) if is_http_scheme(sc) => {
            !r.contains("//") && !r.split('/').next().is_some_and(|h| h.contains('@'))
        }
        Some(_) => false,
        None => !dec.contains("//"),
    }
}
fn decode_base64_any(input: &str) -> Option<Vec<u8>> {
    let t = input.trim_end_matches('=');
    if t.is_empty() || input.len() - t.len() > 2 || t.len() % 4 == 1 {
        return None;
    }
    let (mut out, mut buf, mut bits) = (Vec::with_capacity(t.len() * 3 / 4), 0u32, 0u8);
    for b in t.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        };
        buf = (buf << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Some(out)
}
fn is_valid_mcp_config(encoded: &str) -> bool {
    let Some(bytes) = decode_base64_any(encoded) else {
        return false;
    };
    let Ok(Value::Object(obj)) = serde_json::from_slice::<Value>(&bytes) else {
        return false;
    };
    if obj.get("url").is_some_and(Value::is_string) && obj.contains_key("command") {
        return false;
    }
    if let Some(u) = obj.get("url").and_then(Value::as_str) {
        return u.contains("://")
            && !is_disallowed_scheme(u)
            && !has_ctrl(u)
            && !u.chars().any(char::is_whitespace);
    }
    obj.get("command")
        .and_then(Value::as_str)
        .is_some_and(|c| !c.trim().is_empty() && !has_ctrl(c))
}
fn classify_extended_deep_link(raw: &str) -> DeepLinkKind {
    let Some((_, rest)) = raw.split_once("://") else {
        return DeepLinkKind::Ignore;
    };
    let bf = rest.split_once('#').map_or(rest, |(h, _)| h);
    let (ap, query) = bf.split_once('?').unwrap_or((bf, ""));
    let (auth, rp) = ap.split_once('/').unwrap_or((ap, ""));
    let ap_bad = ap.contains(['\\', ':'])
        || ap.contains("//")
        || ap.contains("..")
        || has_encoded_traversal(ap);
    if ap_bad || auth.is_empty() || auth.contains(['@', '%']) || rp.starts_with('/') {
        return DeepLinkKind::Ignore;
    }
    let Some(name) = percent_decode(rp, false) else {
        return DeepLinkKind::Ignore;
    };
    let n_bad = has_ctrl(&name)
        || name.chars().any(char::is_whitespace)
        || name.contains(['\\', ':', '?', '#'])
        || name.contains("..")
        || name.contains("//")
        || name.starts_with('/')
        || has_encoded_traversal(&name);
    if n_bad {
        return DeepLinkKind::Ignore;
    }
    let mut params = BTreeMap::new();
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (kr, vr) = pair.split_once('=').unwrap_or((pair, ""));
        let (Some(k), Some(v)) = (percent_decode(kr, true), percent_decode(vr, true)) else {
            return DeepLinkKind::Ignore;
        };
        if pair.starts_with('=') || !is_safe_slug(&k, 64) || !is_safe_query_value(vr, &v) {
            return DeepLinkKind::Ignore;
        }
        params.insert(k, v);
    }
    let mut uri = raw.to_owned();
    normalize_hermes_scheme(&mut uri);
    let get = |k| params.get(k).map(String::as_str);
    match auth.to_ascii_lowercase().as_str() {
        "skill"
            if name == "install"
                && get("identifier")
                    .is_some_and(|s| s == s.trim() && is_safe_slug_path(s, 256)) =>
        {
            DeepLinkKind::SkillInstall(uri)
        }
        "blueprint" if is_safe_slug_path(&name, 128) => DeepLinkKind::Blueprint(uri),
        "connections"
            if name == "done"
                && get("op").is_some_and(|s| is_safe_slug(s.trim(), 128))
                && get("status")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .is_none_or(|s| is_safe_slug(s, 64)) =>
        {
            DeepLinkKind::ConnectionsDone(uri)
        }
        "mcp"
            if name == "install"
                && get("name").is_some_and(|s| is_safe_slug(s, 64))
                && get("config").is_some_and(is_valid_mcp_config) =>
        {
            DeepLinkKind::McpInstall(uri)
        }
        "open" if is_safe_slug_path(&name, 256) => {
            let path = format!("/{name}");
            if !is_secondary_path(&path) {
                return DeepLinkKind::Ignore;
            }
            DeepLinkKind::OpenRoute(if query.is_empty() {
                path
            } else {
                format!("{path}?{query}")
            })
        }
        _ => DeepLinkKind::Ignore,
    }
}

pub(crate) fn parse_deep_link_with_dev(raw: &str, allow_dev: bool) -> DeepLinkAction {
    if !is_supported_deep_link_with_dev(raw, allow_dev) {
        return DeepLinkAction::Ignore;
    }
    let Some((_, rest)) = raw.split_once("://") else {
        return DeepLinkAction::Ignore;
    };
    let auth_path = rest.split_once(['?', '#']).map_or(rest, |(head, _)| head);
    if auth_path.contains('\\')
        || auth_path.split('/').any(|seg| seg == "..")
        || has_encoded_traversal(auth_path)
    {
        return DeepLinkAction::Ignore;
    }
    let Ok(action) = parse_plugin_install_deep_link(raw) else {
        return DeepLinkAction::Ignore;
    };
    let scheme = match &action {
        DeepLinkAction::PluginInstall { scheme, .. }
        | DeepLinkAction::PluginCatalogInstall { scheme, .. }
        | DeepLinkAction::Launch { scheme } => *scheme,
        DeepLinkAction::Ignore => return DeepLinkAction::Ignore,
    };
    if scheme == DeepLinkScheme::HermesDev && !allow_dev {
        return DeepLinkAction::Ignore;
    }
    action
}

pub(crate) fn parse_deep_link(raw: &str) -> DeepLinkAction {
    parse_deep_link_with_dev(raw, cfg!(debug_assertions))
}

fn classify_deep_link_with_dev(raw: &str, allow_dev: bool) -> DeepLinkKind {
    let normalize = || {
        let mut out = raw.to_owned();
        normalize_hermes_scheme(&mut out);
        out
    };
    match parse_deep_link_with_dev(raw, allow_dev) {
        DeepLinkAction::Launch { .. } => DeepLinkKind::Launch,
        DeepLinkAction::PluginCatalogInstall { .. }
        | DeepLinkAction::PluginInstall {
            legacy_hint: None, ..
        } => DeepLinkKind::PluginInstall(normalize()),
        DeepLinkAction::PluginInstall {
            legacy_hint: Some(PluginInstallLegacyHint::Agent),
            ..
        } => DeepLinkKind::PluginAgent(normalize()),
        DeepLinkAction::PluginInstall {
            legacy_hint: Some(PluginInstallLegacyHint::Desktop),
            ..
        } => DeepLinkKind::PluginDesktop(normalize()),
        DeepLinkAction::Ignore if is_supported_deep_link_with_dev(raw, allow_dev) => {
            classify_extended_deep_link(raw)
        }
        DeepLinkAction::Ignore => DeepLinkKind::Ignore,
    }
}

/// Validates and classifies a single inbound deep-link URI by delegating to
/// [`parse_plugin_install_deep_link`].
///
/// Rejects unsupported schemes (including `hermes-dev://` outside debug builds),
/// missing or unsafe authorities, traversal segments, backslashes, whitespace,
/// control characters, invalid plugin repo/catalog parameters, and inputs
/// exceeding [`MAX_DEEP_LINK_BYTES`]. Never performs any installation or side
/// effect.
pub fn classify_deep_link(raw: &str) -> DeepLinkKind {
    classify_deep_link_with_dev(raw, cfg!(debug_assertions))
}

fn format_log_line(raw: &str, kind: &DeepLinkKind) -> String {
    if raw.len() > MAX_DEEP_LINK_BYTES {
        return format!("[deep-link] ignored oversized (bytes={})", raw.len());
    }
    let display = crate::runtime::redact_display_url(raw);
    match kind {
        DeepLinkKind::Launch => format!("[deep-link] launch {display}"),
        DeepLinkKind::PluginInstall(_) => format!("[deep-link] queued plugin/install {display}"),
        DeepLinkKind::PluginAgent(_) => format!("[deep-link] queued plugin-agent {display}"),
        DeepLinkKind::PluginDesktop(_) => format!("[deep-link] queued plugin-desktop {display}"),
        DeepLinkKind::SkillInstall(_) => format!("[deep-link] route skill/install {display}"),
        DeepLinkKind::Blueprint(_) => format!("[deep-link] route blueprint {display}"),
        DeepLinkKind::ConnectionsDone(_) => format!("[deep-link] route connections/done {display}"),
        DeepLinkKind::McpInstall(_) => format!("[deep-link] route mcp/install {display}"),
        DeepLinkKind::OpenRoute(_) => format!("[deep-link] route open {display}"),
        DeepLinkKind::Ignore => format!("[deep-link] ignored {display}"),
    }
}

fn open_route_on_workspace(cmd: String, cx: &mut App) {
    let apply = |h: gpui::WindowHandle<crate::WingsWorkspace>, cmd: &str, cx: &mut App| {
        let _ = h.update(cx, |ws, w, cx| {
            let _ = ws.handle_nav_retry_command(cmd, w, cx);
        });
    };
    if let Some(h) = super::focus_or_open_workspace(cx) {
        return apply(h, &cmd, cx);
    }
    cx.spawn(async move |cx| {
        cx.update(|cx| {
            if let Some(h) = cx
                .windows()
                .into_iter()
                .find_map(|w| w.downcast::<crate::WingsWorkspace>())
            {
                apply(h, &cmd, cx);
            }
        });
    })
    .detach();
}
fn record_log_line(line: &str) {
    if !wings_protocol::credentials::os_keychain_denied()
        && let Some(dir) = wings_platform::app_log::config_dir()
    {
        let _ = wings_platform::app_log::append_line_in(&dir, line);
    }
}

/// Validates, logs (redacted), and dispatches a single inbound deep link.
///
/// - [`DeepLinkKind::Launch`] focuses or opens the workspace window.
/// - Plugin variants push the normalized URI onto [`PendingDeepLinks`] (capped
///   at [`MAX_PENDING_DEEP_LINKS`]), focus/open the workspace window, and notify
///   it so the confirmation modal drains the queue. Plugins are never
///   auto-installed and startup stays at zero live webviews.
/// - [`DeepLinkKind::Ignore`] logs a redacted entry without opening a window.
pub fn dispatch_deep_link(raw: &str, cx: &mut App) {
    let kind = classify_deep_link(raw);
    record_log_line(&format_log_line(raw, &kind));
    if let DeepLinkKind::ConnectionsDone(uri) = &kind
        && crate::connection_glue::finish_link(uri, cx)
    {
        return;
    }
    match kind {
        DeepLinkKind::Launch => {
            let _ = super::focus_or_open_workspace(cx);
        }
        DeepLinkKind::PluginInstall(url)
        | DeepLinkKind::PluginAgent(url)
        | DeepLinkKind::PluginDesktop(url) => {
            cx.default_global::<PendingDeepLinks>().push(url);
            if let Some(h) = super::focus_or_open_workspace(cx) {
                let _ = h.update(cx, |_, _, cx| cx.notify());
            }
        }
        DeepLinkKind::SkillInstall(_)
        | DeepLinkKind::Blueprint(_)
        | DeepLinkKind::ConnectionsDone(_)
        | DeepLinkKind::McpInstall(_)
        | DeepLinkKind::OpenRoute(_) => {
            if let Some(route) = kind.secondary_route() {
                open_route_on_workspace(format!("{NAV_RETRY_PREFIX}{route}"), cx);
            }
        }
        DeepLinkKind::Ignore => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    macro_rules! b { ($($t:tt)*) => { $($t)* }; }
    fn b64url(s: &str) -> String {
        b! {
            const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
            let (mut out, mut buf, mut bits) = (String::new(), 0u32, 0u8);
            for byte in s.bytes() {
                buf = (buf << 8) | u32::from(byte);
                bits += 8;
                while bits >= 6 { bits -= 6; out.push(A[((buf >> bits) & 63) as usize] as char); }
            }
            if bits > 0 { out.push(A[((buf << (6 - bits)) & 63) as usize] as char); }
            out
        }
    }

    fn owned(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    #[test]
    fn normalize_hermes_scheme_lowercases_prefix_only() {
        b! {
            for (raw, want) in [
                ("HERMES://Launch/SubPath?Repo=Owner/Name#Frag", "hermes://Launch/SubPath?Repo=Owner/Name#Frag"),
                ("HeRmEs-DeV://Plugin/install?Catalog=MyPkg", "hermes-dev://Plugin/install?Catalog=MyPkg"),
                ("HTTPS://Example.COM/Path", "HTTPS://Example.COM/Path"),
                ("h\u{00e9}", "h\u{00e9}"),
            ] { let mut s = raw.to_owned(); normalize_hermes_scheme(&mut s); assert_eq!(s, want); }
        }
    }
    #[test]
    fn extract_deep_links_filters_normalizes_and_caps_at_batch_limit() {
        b! {
            let exact = format!("hermes://launch/{}", "a".repeat(MAX_DEEP_LINK_BYTES - "hermes://launch/".len()));
            let mut args = owned(&["--fixture", "https://example.com", "hermes://", "hermes-dev://", "hermes://launch bad", "hermes://launch\nbad", "hermes://launch\rbad", "hermes://launch\0bad", "hermes://launch\tbad"]);
            args.push(format!("{exact}b"));
            args.push(exact.clone());
            args.extend((0..24).map(|i| format!("HERMES://launch/{i}")));
            let extracted = extract_deep_links(&args);
            assert!(extracted.len() == MAX_DEEP_LINK_BATCH && extracted[0] == exact && extracted[1] == "hermes://launch/0" && extracted[15] == "hermes://launch/14");
        }
    }
    #[test]
    fn classify_deep_link_routes_supported_and_rejects_invalid() {
        b! {
            assert_eq!(classify_deep_link("hermes://launch"), DeepLinkKind::Launch);
            assert_eq!(classify_deep_link("HERMES://Launch/Main?from=web"), DeepLinkKind::Launch);
            assert_eq!(classify_deep_link("HERMES-DEV://launch"), if cfg!(debug_assertions) { DeepLinkKind::Launch } else { DeepLinkKind::Ignore });
            assert_eq!(classify_deep_link("HERMES://plugin/install?catalog=Sample"), DeepLinkKind::PluginInstall("hermes://plugin/install?catalog=Sample".to_owned()));
            assert_eq!(classify_deep_link("hermes-dev://plugin/install?repo=Owner/Pkg"), if cfg!(debug_assertions) { DeepLinkKind::PluginInstall("hermes-dev://plugin/install?repo=Owner/Pkg".to_owned()) } else { DeepLinkKind::Ignore });
            assert_eq!(classify_deep_link("HERMES://plugin-agent/Owner/MyAgent"), DeepLinkKind::PluginAgent("hermes://plugin-agent/Owner/MyAgent".to_owned()));
            assert_eq!(classify_deep_link("HERMES://plugin-agent/MyAgent"), DeepLinkKind::Ignore);
            assert_eq!(classify_deep_link("hermes://plugin-desktop?repo=Owner/Ui"), DeepLinkKind::PluginDesktop("hermes://plugin-desktop?repo=Owner/Ui".to_owned()));
            let oversized = format!("hermes://launch/{}", "x".repeat(MAX_DEEP_LINK_BYTES));
            for rejected in ["", "https://example.com", "hermes://", "hermes-dev://", "hermes://unknown", "hermes://plugin", "hermes://plugin/remove", "hermes://plugin/INSTALL", "hermes://launch?a=1 b=2", "hermes://launch\x1b[31m", "hermes://launch\x7f", "hermes://user:pw@launch", "hermes://launch:8080", "hermes://la%75nch", "hermes://plugin\\install", "hermes://plugin/install/../../etc", "hermes://plugin/install\\bad", oversized.as_str()] {
                assert_eq!(classify_deep_link(rejected), DeepLinkKind::Ignore, "expected Ignore for {rejected:?}");
            }
        }
    }

    #[test]
    fn pending_deep_links_enforces_cap_and_fifo_drain() {
        let mut queue = PendingDeepLinks::default();
        assert!(queue.is_empty());
        assert_eq!(queue.len(), 0);

        for i in 0..20 {
            queue.push(format!("hermes://plugin/install?catalog=p{i}"));
        }
        assert!(!queue.is_empty());
        assert_eq!(queue.len(), MAX_PENDING_DEEP_LINKS);

        let drained = queue.drain_all();
        assert_eq!(drained.len(), MAX_PENDING_DEEP_LINKS);
        assert_eq!(drained[0], "hermes://plugin/install?catalog=p4");
        assert_eq!(drained[15], "hermes://plugin/install?catalog=p19");
        assert!(queue.is_empty());
        assert_eq!(queue.len(), 0);
        assert!(queue.drain_all().is_empty());
    }

    #[test]
    fn confirmed_deep_links_enforces_cap_and_fifo_drain() {
        let mut queue = ConfirmedDeepLinks::default();
        assert!(queue.is_empty());
        assert_eq!(queue.len(), 0);

        for i in 0..20 {
            queue.push(serde_json::json!({"kind": "plugin", "name": "install", "params": {"catalog": format!("p{i}")}}));
        }
        assert!(!queue.is_empty());
        assert_eq!(queue.len(), MAX_CONFIRMED_DEEP_LINKS);

        let drained = queue.drain_all();
        assert_eq!(drained.len(), MAX_CONFIRMED_DEEP_LINKS);
        assert_eq!(drained[0]["params"]["catalog"], "p4");
        assert_eq!(drained[15]["params"]["catalog"], "p19");
        assert!(queue.is_empty());
        assert_eq!(queue.len(), 0);
        assert!(queue.drain_all().is_empty());
    }

    #[test]
    fn hermes_dev_scheme_is_dropped_when_dev_flag_disabled() {
        let uri = "hermes-dev://plugin/install?repo=Owner/Pkg";
        assert_eq!(parse_deep_link_with_dev(uri, false), DeepLinkAction::Ignore);
        assert_eq!(
            classify_deep_link_with_dev(uri, false),
            DeepLinkKind::Ignore
        );
        assert!(!is_supported_deep_link_with_dev(uri, false));
        assert_eq!(
            parse_deep_link_with_dev("HERMES-DEV://launch", false),
            DeepLinkAction::Ignore
        );
        assert!(matches!(
            parse_deep_link_with_dev(uri, true),
            DeepLinkAction::PluginInstall {
                scheme: DeepLinkScheme::HermesDev,
                ..
            }
        ));
        assert_eq!(
            parse_deep_link_with_dev("hermes://launch/../etc", true),
            DeepLinkAction::Ignore
        );
        assert_eq!(MAX_DEEP_LINK_BYTES, 2_048);
    }

    #[test]
    fn format_log_line_redacts_query_fragment_and_oversized_payloads() {
        let uri = "hermes://plugin/install?repo=a/b&k=hidden_value#frag_secret";
        let kind = classify_deep_link(uri);
        let line = format_log_line(uri, &kind);
        assert!(line.contains("hermes://plugin/install"));
        assert!(!line.contains("hidden_value"));
        assert!(!line.contains("frag_secret"));

        let huge = format!("hermes://launch/{}", "s".repeat(MAX_DEEP_LINK_BYTES + 5));
        let huge_line = format_log_line(&huge, &DeepLinkKind::Ignore);
        assert!(huge_line.contains("oversized"));
        assert!(!huge_line.contains("ssss"));
    }

    #[gpui::test]
    fn dispatch_deep_link_queues_plugin_without_mounting_webviews(cx: &mut gpui::TestAppContext) {
        crate::install_test_guards();
        let options = crate::RuntimeOptions {
            fixture_mode: true,
            ..crate::RuntimeOptions::default()
        };
        cx.update(|cx| crate::globals::register_globals(cx, options, None));

        cx.update(|cx| {
            dispatch_deep_link("https://ignored.example/x", cx);
            assert!(cx.windows().is_empty());
            assert!(cx.try_global::<PendingDeepLinks>().is_none());

            dispatch_deep_link("HERMES://plugin/install?catalog=Alpha", cx);
            dispatch_deep_link("hermes://launch", cx);
        });
        cx.run_until_parked();

        cx.update(|cx| {
            assert_eq!(cx.windows().len(), 1);
            assert_eq!(crate::globals::webview_count(cx), 0);
            assert!(cx.default_global::<PendingDeepLinks>().is_empty());
            assert!(cx.try_global::<ConfirmedDeepLinks>().is_none());
            let win = cx
                .windows()
                .into_iter()
                .find_map(|w| w.downcast::<crate::WingsWorkspace>())
                .expect("workspace window");
            let summary = win
                .read_with(cx, |ws, _| {
                    ws.deep_link_confirm
                        .as_ref()
                        .map(modal::DeepLinkConfirmState::summary_text)
                })
                .expect("read workspace");
            assert_eq!(summary.as_deref(), Some("Catalog plugin: Alpha"));
        });
    }
    #[gpui::test]
    fn extended_deep_links_validate_reject_and_dispatch(cx: &mut gpui::TestAppContext) {
        b! {
            use wings_shell::model::NavDestination as D;
            crate::install_test_guards();
            let http_cfg = b64url(r#"{"url":"https://mcp.example.com"}"#);
            let cmd_cfg = b64url(r#"{"command":"npx","args":["-y","demo"]}"#);
            let mcp_http = format!("HERMES://mcp/install?name=ctx7&config={http_cfg}");
            let mcp_cmd = format!("hermes://mcp/install?name=my_srv-1.2&config={cmd_cfg}");
            assert_eq!(classify_deep_link("HERMES://skill/install?identifier=nous/web-search"), DeepLinkKind::SkillInstall("hermes://skill/install?identifier=nous/web-search".into()));
            assert_eq!(classify_deep_link("hermes://blueprint/morning-brief?time=08:00"), DeepLinkKind::Blueprint("hermes://blueprint/morning-brief?time=08:00".into()));
            assert_eq!(classify_deep_link("hermes://connections/done?op=op-123&status=ok"), DeepLinkKind::ConnectionsDone("hermes://connections/done?op=op-123&status=ok".into()));
            assert_eq!(classify_deep_link("hermes://connections/done?op=op-1"), DeepLinkKind::ConnectionsDone("hermes://connections/done?op=op-1".into()));
            assert_eq!(classify_deep_link(&mcp_http), DeepLinkKind::McpInstall(format!("hermes://mcp/install?name=ctx7&config={http_cfg}")));
            assert_eq!(classify_deep_link(&mcp_cmd), DeepLinkKind::McpInstall(mcp_cmd));
            assert_eq!(classify_deep_link("HERMES://open/settings?tab=config:appearance#sec"), DeepLinkKind::OpenRoute("/settings?tab=config:appearance".into()));
            assert_eq!(classify_deep_link("hermes://open/capabilities?tab=skills"), DeepLinkKind::OpenRoute("/capabilities?tab=skills".into()));
            assert_eq!(classify_deep_link("hermes://open/kanban"), DeepLinkKind::OpenRoute("/kanban".into()));
            assert_eq!(classify_deep_link_with_dev("hermes-dev://open/settings", false), DeepLinkKind::Ignore);
            assert_eq!(classify_deep_link_with_dev("hermes-dev://open/settings", true), DeepLinkKind::OpenRoute("/settings".into()));
            assert_eq!(classify_deep_link("hermes://skill/install?identifier=a").secondary_route(), Some("/capabilities?tab=skills"));
            assert_eq!(classify_deep_link("hermes://blueprint/x").secondary_route(), Some("/cron"));
            assert_eq!(classify_deep_link("hermes://connections/done?op=x").secondary_route(), Some("/connections"));
            assert_eq!(classify_deep_link(&mcp_http).secondary_route(), Some("/connections?tab=connectors"));
            let bad_mcp = [r#"{"url":"file:///etc/passwd"}"#, r#"{"url":"javascript:alert(1)"}"#, r#"{"url":"https://a.example","command":"ls"}"#, r#"{"command":"   "}"#, "[]"];
            for raw_json in bad_mcp { assert_eq!(classify_deep_link(&format!("hermes://mcp/install?name=x&config={}", b64url(raw_json))), DeepLinkKind::Ignore, "{raw_json}"); }
            let huge = format!("hermes://open/settings?q={}", "a".repeat(MAX_DEEP_LINK_BYTES));
            let bad_urls = ["javascript:alert(1)", "file:///etc/passwd", "ftp://example.com", "data:text/html,hi", "hermes://open", "hermes://open/", "hermes://open//evil", "hermes://open/%2fevil", "hermes://open/settings/../etc", "hermes://open/settings/%2e%2e/etc", "hermes://open/settings/%2E%2E/etc", "hermes://open/settings/%252e%252e/etc", "hermes://open/settings\\etc", "hermes://open/settings%5cetc", "hermes://open/settings//sub", "hermes://open/javascript:alert(1)", "hermes://open/javascript%3aalert(1)", "hermes://open/unknown-route", "hermes://open/settings?next=//evil.com", "hermes://open/settings?next=%2f%2fevil.com", "hermes://open/settings?next=javascript:alert(1)", "hermes://open/settings?next=file:///etc/passwd", "hermes://open/settings?next=ftp://evil.com", "hermes://open/settings?q=a%00b", "hermes://open/settings?q=%2e%2e", "hermes://open/settings?q=a\\b", "hermes://open/settings?=1", "hermes://open/settings?bad=1%zz", "hermes://skill/install", "hermes://skill/install?identifier=%20pad", "hermes://skill/install?identifier=../bad", "hermes://skill/remove?identifier=ok", "hermes://skill/INSTALL?identifier=ok", "hermes://blueprint", "hermes://blueprint/", "hermes://blueprint/..", "hermes://connections/done", "hermes://connections/done?op=", "hermes://connections/done?op=..", "hermes://connections/done?op=ok&status=a/b", "hermes://mcp/install?name=x", "hermes://mcp/install?name=x&config=!!!", "hermes://mcp/install?name=../x&config=e30", "hermes://launch/%2e%2e/etc", huge.as_str()];
            for u in bad_urls { assert_eq!(classify_deep_link(u), DeepLinkKind::Ignore, "expected Ignore for {u:?}"); }
            assert!(!format_log_line(&mcp_http, &classify_deep_link(&mcp_http)).contains(&http_cfg));
            let opts = crate::RuntimeOptions { fixture_mode: true, ..crate::RuntimeOptions::default() };
            cx.update(|cx| crate::globals::register_globals(cx, opts, None));
            let cases = [("hermes://skill/install?identifier=nous/s", D::Market, "/capabilities?tab=skills"), ("hermes://connections/done?op=o1", D::Connections, "/connections"), (mcp_http.as_str(), D::Connections, "/connections?tab=connectors"), ("hermes://blueprint/b1", D::Routines, "/cron"), ("hermes://open/settings?tab=billing", D::Settings, "/settings?tab=billing")];
            for (u, want_nav, want_route) in cases {
                cx.update(|cx| dispatch_deep_link(u, cx));
                cx.run_until_parked();
                cx.update(|cx| {
                    assert!(cx.try_global::<ConfirmedDeepLinks>().is_none());
                    let w = cx.windows().into_iter().find_map(|w| w.downcast::<crate::WingsWorkspace>()).expect("ws");
                    let got = w.read_with(cx, |ws, cx| (ws.shell.active_nav, ws.secondary.status(cx).route, ws.deep_link_confirm.is_none())).unwrap();
                    assert_eq!(got, (want_nav, Some(want_route.into()), true), "{u}");
                });
            }
        }
    }
}
