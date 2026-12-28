//! `AtDocumentStart` bootstrap script and chrome-hiding CSS for the embedded Portal bundle.
//! Installs `window.hermesDesktop` in native-contract mode (without setting
//! browser-hosted flags), synchronously hydrates `uiPreferences.snapshot` and
//! pre-paint theme palette keys before `index.html`'s inline script runs,
//! exposes `window.__wingsRecv` (aliased as `window.__wingsReceive`), routes
//! guest requests with correlation IDs, intercepts `HashRouter` navigations back to chat, and injects the CSS.

use super::script_plugins::{PLUGIN_BOOTSTRAP_JS, PLUGIN_STUBS_JS};
use super::script_settings::SETTINGS_BRIDGE_JS;
use super::script_stubs::BRIDGE_STUBS_JS;
use super::{EmbedError, PortalEmbedConfig, normalize_route, script_setup::setup_js};
use super::{script_find::FIND_JS, script_leave::LEAVE_PAGE_JS};
use super::{script_native::NATIVE_JS, script_quiet::QUIET_PAGE_JS, script_roster::ROSTER_JS};
use crate::bridge::{
    BRIDGE_VERSION, BridgePlatform, EmbedMode, PORTAL_BRIDGE_HANDLER, PortalAccent, ThemeState,
};
use serde::Serialize;
use serde_json::Value;
/// Handler alias checked alongside [`PORTAL_BRIDGE_HANDLER`].
pub const PORTAL_EMBED_BRIDGE_HANDLER: &str = "wingsPortalBridge";

pub use super::css::{CHROME_HIDING_CSS, build_chrome_hiding_css};
pub use super::script_escape::{escape_js_json, escape_js_string};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BootstrapPayload<'a> {
    bridge_version: u32,
    primary_handler: &'static str,
    compat_handler: &'static str,
    initial_route: String,
    hide_chrome: bool,
    chrome_css: &'static str,
    theme: ThemeState,
    accent: PortalAccent,
    profile: &'a str,
    session_id: &'a Option<String>,
    connection_id: &'a str,
    gateway_display_url: &'a str,
    local_models_enabled: bool,
    embed_mode: EmbedMode,
    platform: BridgePlatform,
    window_support: crate::native_window::WindowSupport,
    app_version: &'a str,
    find_text: &'a super::FindText,
    ui_preferences_snapshot: &'a Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    plugin_decisions: Option<&'a Value>,
}

/// Builds the complete `AtDocumentStart` JavaScript source for `config`.
///
/// It holds no secrets, and all interpolated metadata is escaped for JavaScript and HTML.
pub fn build_at_document_start_script(config: &PortalEmbedConfig) -> Result<String, EmbedError> {
    let initial_route = normalize_route(&config.initial_route);
    let mut theme = config.theme.clone();
    theme.accent = config.accent;

    let payload = BootstrapPayload {
        bridge_version: BRIDGE_VERSION,
        primary_handler: PORTAL_BRIDGE_HANDLER,
        compat_handler: PORTAL_EMBED_BRIDGE_HANDLER,
        initial_route,
        hide_chrome: true,
        chrome_css: CHROME_HIDING_CSS,
        theme,
        accent: config.accent,
        profile: &config.profile,
        session_id: &config.session_id,
        connection_id: &config.connection_id,
        gateway_display_url: &config.gateway_display_url,
        local_models_enabled: config.local_models_enabled,
        embed_mode: config.embed_mode,
        platform: config.platform,
        window_support: config.window_support,
        app_version: &config.app_version,
        find_text: &config.find_text,
        ui_preferences_snapshot: &config.ui_preferences_snapshot,
        plugin_decisions: config.plugin_decisions.as_ref(),
    };
    let bootstrap_json = escape_js_json(&payload)?;
    Ok(format!(
        "(function(B){{\n\"use strict\";\n{BODY}\n{LEAVE_PAGE_JS}\n{ROSTER_JS}\n{LEAN}\n{LIB}\n{QUIET_PAGE_JS}\n{NATIVE_JS}\n{SETUP}\n{FIND_JS}\n{PBOOT}\n{SETTINGS}\n{STUBS}\n{PSTUBS}\n{TAIL}\n{KEYS}\n}})({bootstrap_json});\n",
        BODY = BOOTSTRAP_JS_BODY,
        SETUP = setup_js(config.setup),
        PBOOT = PLUGIN_BOOTSTRAP_JS,
        SETTINGS = SETTINGS_BRIDGE_JS,
        STUBS = BRIDGE_STUBS_JS,
        PSTUBS = PLUGIN_STUBS_JS,
        TAIL = BOOTSTRAP_JS_TAIL,
        LEAN = super::script_lean::LEAN_JS,
        LIB = super::script_library::LIBRARY_JS,
        KEYS = super::script_keys::RECORDER_JS
    ))
}

const BOOTSTRAP_JS_BODY: &str = r###"if (typeof window === "undefined" || window.__wingsPortalInstalled || (window.location || {}).pathname === "/__wings_blank") { return; }
window.__wingsPortalInstalled = true;

var bootStart = Date.now();
var reqTag = ""; try { reqTag = crypto.randomUUID().slice(0, 8); } catch (_) {}
if (!reqTag) { reqTag = (Math.random().toString(36) + "00000000").slice(2, 10); }
var reqSeq = 0;
var pending = Object.create(null);
var uiPrefListeners = [];
var connListeners = [];
var focusSessionListeners = [];
var defaultProfileListeners = [];
var zoomListeners = [];
var beforeUnloadSet = typeof Set === "function" ? new Set() : null;
var inFlightWrites = 0;
var activeWorkCount = 0;
var lastDirty = false;
var bootThemeApplied = false;
var bootRootSeeded = false;
var bootObserver = null;
var hostNavigating = false, expectedHostHash = null, hostNavTimer = null;
function clearHostNav() { expectedHostHash = null; if (hostNavTimer !== null) { clearTimeout(hostNavTimer); hostNavTimer = null; } }
var initialHash = (typeof window.location === "object" && window.location && typeof window.location.hash === "string")
  ? window.location.hash.replace(/^#/, "").trim()
  : "";
var lastRoute = initialHash
  ? (initialHash.charAt(0) === "/" ? initialHash : "/" + initialHash)
  : (B.initialRoute || "/settings");
var state = {
  theme: B.theme || {},
  accent: B.accent || "blue",
  profile: B.profile || "default",
  sessionId: B.sessionId || null,
  connectionId: B.connectionId || "local",
  gatewayDisplayUrl: B.gatewayDisplayUrl || "",
  visible: true
};

function isCustomAccent(s) { return typeof s === "string" && /^#[\da-f]{6}$/i.test(s); }
function clampCh(v) { return Math.max(0, Math.min(255, Math.round(v))); }
function mixRgb(a, b, t) { return [clampCh(a[0] + (b[0] - a[0]) * t), clampCh(a[1] + (b[1] - a[1]) * t), clampCh(a[2] + (b[2] - a[2]) * t)]; }
function chLum(v) { var n = v / 255; return n <= 0.03928 ? n / 12.92 : Math.pow((n + 0.055) / 1.055, 2.4); }
function relLum(c) { return 0.2126 * chLum(c[0]) + 0.7152 * chLum(c[1]) + 0.0722 * chLum(c[2]); }
function contrastRgb(a, b) { var la = relLum(a), lb = relLum(b); return (Math.max(la, lb) + 0.05) / (Math.min(la, lb) + 0.05); }
function toHex(c) { return "#" + c.map(function (v) { var x = clampCh(v).toString(16); return x.length < 2 ? "0" + x : x; }).join(""); }
function ensureContrast(c, bg, min, step) {
  if (contrastRgb(c, bg) >= min) { return c; }
  var pole = relLum(bg) < 0.5 ? [255, 255, 255] : [0, 0, 0], best = c;
  for (var a = step; a <= 1.0001; a += step) { best = mixRgb(c, pole, Math.min(a, 1)); if (contrastRgb(best, bg) >= min) { return best; } }
  return best;
}

function normalizeSkin(raw) {
  var s = typeof raw === "string" ? raw.trim() : "";
  return (!s || s.toLowerCase() === "default") ? "portal" : s;
}

function defaultUiPrefValues(theme, accent) {
  var t = (theme && typeof theme === "object") ? theme : {};
  var mode = (typeof t.mode === "string" && t.mode) ? t.mode : "dark";
  return {
    "hermes.desktop.agentShell.v1": "true",
    "hermes-desktop-mode-v1": mode,
    "hermes-desktop-theme-v2": normalizeSkin(t.skin),
    "hermes.desktop.portalAccent.v1": String(accent || t.accent || "blue"),
    "hermes.desktop.guidance.v1": "{\"firstTimeSplash\":\"seen\",\"renameSplash\":\"not_applicable\"}"
  };
}

function isUnsafeKey(k) {
  return k === "__proto__" || k === "constructor" || k === "prototype";
}

function copyStringMap(src, dst) {
  if (!src || typeof src !== "object" || Array.isArray(src)) { return; }
  var keys = Object.keys(src);
  for (var i = 0; i < keys.length; i += 1) {
    var k = keys[i];
    if (isUnsafeKey(k)) { continue; }
    if (typeof src[k] === "string") { dst[k] = src[k]; }
  }
}

function normalizeSnapshot(raw, theme, accent, prev, forceAccent) {
  var defaults = defaultUiPrefValues(theme, accent);
  var values = Object.assign({}, defaults);
  var revision = 1;
  var generation = (prev && typeof prev.generation === "string") ? prev.generation : undefined;
  if (prev && prev.values && typeof prev.values === "object") {
    copyStringMap(prev.values, values);
    if (theme && theme.mode) { values["hermes-desktop-mode-v1"] = String(theme.mode); }
    values["hermes-desktop-theme-v2"] = normalizeSkin(theme && theme.skin);
    var nextAcc = String(accent || (theme && theme.accent) || "").trim();
    if (nextAcc && (forceAccent || isCustomAccent(nextAcc) || !isCustomAccent(String(values["hermes.desktop.portalAccent.v1"] || "").trim()))) {
      values["hermes.desktop.portalAccent.v1"] = isCustomAccent(nextAcc) ? nextAcc.toLowerCase() : nextAcc;
    }
    if (typeof prev.revision === "number" && isFinite(prev.revision)) { revision = prev.revision + 1; }
  }
  if (raw && typeof raw === "object" && !Array.isArray(raw)) {
    if (typeof raw.exists === "boolean" && raw.values && typeof raw.values === "object") {
      copyStringMap(raw.values, values);
      if (prev && !Array.isArray(raw.values)) {
        var rk = Object.keys(raw.values);
        for (var i = 0; i < rk.length; i += 1) {
          var k = rk[i];
          if (isUnsafeKey(k) || (raw.values[k] !== null && raw.values[k] !== undefined)) { continue; }
          if (Object.prototype.hasOwnProperty.call(defaults, k)) { values[k] = defaults[k]; } else { delete values[k]; }
        }
      }
      if (typeof raw.revision === "number" && isFinite(raw.revision)) { revision = raw.revision; }
      if (typeof raw.generation === "string") { generation = raw.generation; }
    } else {
      copyStringMap(raw, values);
    }
  }
  var out = { exists: true, revision: revision, values: values };
  if (generation !== undefined) { out.generation = generation; }
  return out;
}

var snapshot = normalizeSnapshot(B.uiPreferencesSnapshot, state.theme, state.accent, null);

var SECONDARY_PREFIXES = [
  "/settings", "/capabilities", "/connections", "/messaging", "/artifacts", "/inbox", "/cron",
  "/profiles", "/agents", "/command-center", "/starmap", "/webhooks", "/session-import",
  "/design-system", "/kanban", "/move-to-cloud"
];

function addListener(list, cb) {
  if (typeof cb === "function") { list.push(cb); }
  return function unsubscribe() {
    var idx = list.indexOf(cb);
    if (idx !== -1) { list.splice(idx, 1); }
  };
}

function emitListeners(list, arg, more) {
  var copy = list.slice();
  for (var i = 0; i < copy.length; i += 1) {
    try { copy[i](arg, more); } catch (_) {}
  }
}

function noopSub() { return function () {}; }

function postRaw(envelope) {
  try {
    var wk = window.webkit && window.webkit.messageHandlers;
    var handler = wk && (wk[B.primaryHandler] || wk[B.compatHandler]);
    if (handler && typeof handler.postMessage === "function") {
      handler.postMessage(JSON.stringify(envelope));
      return true;
    }
    var cw = window.chrome && window.chrome.webview;
    if (cw && typeof cw.postMessage === "function") {
      cw.postMessage(envelope);
      return true;
    }
  } catch (_) {}
  return false;
}

function sendEvt(type, payload) {
  if (type === "guest.themeReported" && !bootThemeApplied) {
    bootThemeApplied = true;
    try {
      var root = typeof document !== "undefined" && document.documentElement;
      if (root && typeof root.removeAttribute === "function") {
        root.removeAttribute("data-wings-boot-paint");
      }
    } catch (_) {}
  }
  postRaw({ v: B.bridgeVersion, kind: "evt", type: type, payload: payload || {} });
}

function sendRes(id, ok, payload, error) {
  var msg = { v: B.bridgeVersion, kind: "res", id: String(id), ok: Boolean(ok) };
  if (ok) { msg.payload = payload; } else { msg.error = error || { code: "error", message: "request failed" }; }
  postRaw(msg);
}

function sendReq(type, payload, timeoutMs) {
  return new Promise(function (resolve, reject) {
    reqSeq += 1;
    var id = "wreq-" + reqTag + "-" + reqSeq;
    var body = Object.assign({}, payload || {}, { id: id });
    var timer = null;
    if (isFinite(timeoutMs) && timeoutMs > 0) {
      timer = setTimeout(function () {
        if (pending[id]) {
          delete pending[id];
          var err = new Error("Bridge request timed out: " + type); err.code = "timeout"; reject(err);
        }
      }, Math.min(timeoutMs, 2147483647));
    }
    pending[id] = { resolve: resolve, reject: reject, timer: timer };
    if (!postRaw({ v: B.bridgeVersion, kind: "req", id: id, type: type, payload: body })) {
      if (timer) { clearTimeout(timer); }
      delete pending[id];
      reject(new Error("Portal bridge handler unavailable"));
    }
  });
}

function bridgeCall(method, args, timeoutMs) {
  var ms = (timeoutMs === undefined || timeoutMs === null) ? 30000 : Number(timeoutMs);
  if (!isFinite(ms) || ms < 0) { ms = 30000; }
  return sendReq("guest.bridge", { method: method, args: Array.isArray(args) ? args : [] }, ms);
}

function settlePending(id, ok, payload, errObj) {
  var entry = pending[id];
  if (!entry) { return; }
  delete pending[id];
  if (entry.timer) { clearTimeout(entry.timer); }
  if (ok) {
    entry.resolve(payload);
    return;
  }
  var message = (errObj && errObj.message) ? String(errObj.message) : "Bridge request failed";
  var err = new Error(message);
  if (errObj && typeof errObj === "object") {
    err.code = errObj.code;
    err.status = errObj.status;
    err.body = errObj.body;
  }
  entry.reject(err);
}

function dirtyReasons() {
  var reasons = [];
  if (inFlightWrites > 0) { reasons.push("in-flight-write"); }
  if (activeWorkCount > 0) { reasons.push("active-work"); }
  if (beforeUnloadSet && beforeUnloadSet.size > 0) { reasons.push("beforeunload-guard"); }
  return reasons;
}

function syncDirtyState() {
  var reasons = dirtyReasons();
  var dirty = reasons.length > 0;
  if (dirty !== lastDirty) {
    lastDirty = dirty;
    sendEvt("guest.dirtyStateChanged", { dirty: dirty, reasons: reasons });
  }
}

function syncRootAttrs(theme, accent) {
  try {
    var root = typeof document !== "undefined" && document.documentElement;
    if (!root) { return; }
    var search = (typeof window.location === "object" && window.location && typeof window.location.search === "string")
      ? window.location.search : "";
    var forceClassic = /(?:^|[?&])shell=classic(?:&|$)/.test(search);
    var hasRm = typeof root.removeAttribute === "function";
    if (typeof root.setAttribute === "function") {
      if (!forceClassic) { root.setAttribute("data-shell", "portal"); }
      var t = (theme && typeof theme === "object") ? theme : {};
      var mode = t.resolvedMode || t.mode || "";
      if (mode === "dark" || mode === "light") {
        root.setAttribute("data-hermes-mode", mode);
        if (root.classList && typeof root.classList.toggle === "function") {
          root.classList.toggle("dark", mode === "dark");
        }
      }
      var skin = normalizeSkin(t.skin);
      root.setAttribute("data-hermes-theme", skin);
      if (skin !== "portal") { root.setAttribute("data-custom-skin", ""); }
      else if (hasRm) { root.removeAttribute("data-custom-skin"); }
      var acc = String(accent || t.accent || "").trim(), st = root.style;
      if (isCustomAccent(acc)) {
        var hex = acc.toLowerCase(), rgb = [parseInt(hex.slice(1, 3), 16), parseInt(hex.slice(3, 5), 16), parseInt(hex.slice(5, 7), 16)];
        root.setAttribute("data-portal-accent", "custom");
        if (st && typeof st.setProperty === "function") {
          st.setProperty("--portal-custom-fill", hex);
          st.setProperty("--portal-custom-on", contrastRgb(rgb, [255, 255, 255]) >= contrastRgb(rgb, [0, 0, 0]) ? "#ffffff" : "#000000");
          st.setProperty("--portal-custom-light", toHex(ensureContrast(rgb, mixRgb([0xf2, 0xf2, 0xf2], rgb, 0.12), 5, 0.05)));
          st.setProperty("--portal-custom-dark", toHex(ensureContrast(rgb, mixRgb([0x0b, 0x0b, 0x24], rgb, 0.25), 5, 0.05)));
        }
      } else {
        if (st && typeof st.removeProperty === "function") { ["fill", "on", "light", "dark"].forEach(function (k) { st.removeProperty("--portal-custom-" + k); }); }
        if (acc && acc !== "blue") { root.setAttribute("data-portal-accent", acc); } else if (hasRm) { root.removeAttribute("data-portal-accent"); }
      }
      if (B.hideChrome) { root.setAttribute("data-global-nav-collapsed", "true"); }
    }
    if (typeof root.getAttribute === "function" && hasRm &&
        root.getAttribute("data-hermes-desktop-host") === "browser") {
      root.removeAttribute("data-hermes-desktop-host");
    }
  } catch (_) {}
}

function seedBootPalette(theme) {
  syncRootAttrs(theme, state.accent);
  if (!theme || typeof theme !== "object") { return; }
  var pageBg = theme.pageBg || theme.chromeBg || "";
  var resolvedMode = theme.resolvedMode || "";
  try {
    if (typeof window.localStorage !== "undefined" && window.localStorage) {
      if (pageBg) { window.localStorage.setItem("hermes-boot-background", String(pageBg)); }
      if (resolvedMode) { window.localStorage.setItem("hermes-boot-color-scheme", String(resolvedMode)); }
    }
  } catch (_) {}
  try {
    var root = typeof document !== "undefined" && document.documentElement;
    if (root && !bootRootSeeded) {
      bootRootSeeded = true;
      if (bootObserver) { try { bootObserver.disconnect(); } catch (_) {} bootObserver = null; }
    }
    if (root && root.style) {
      if (pageBg) {
        root.style.backgroundColor = String(pageBg);
        if (typeof root.style.setProperty === "function") {
          root.style.setProperty("--hermes-boot-background", String(pageBg));
        }
      }
      if (resolvedMode) { root.style.colorScheme = String(resolvedMode); }
    }
    if (root && pageBg && typeof root.setAttribute === "function") {
      root.setAttribute("data-hermes-boot-paint", "");
      if (!bootThemeApplied) { root.setAttribute("data-wings-boot-paint", ""); }
    }
  } catch (_) {}
}

function injectChromeCss() {
  if (!B.hideChrome || typeof document === "undefined") { return; }
  var target = document.head || document.documentElement;
  if (!target) { return; }
  var existing = document.getElementById && document.getElementById("wings-embed-chrome-hide");
  if (existing) {
    if (document.head && typeof document.head.appendChild === "function" &&
        (existing.parentNode !== document.head || document.head.lastChild !== existing)) {
      document.head.appendChild(existing);
    }
    return;
  }
  if (typeof document.createElement !== "function" || typeof target.appendChild !== "function") { return; }
  var style = document.createElement("style");
  style.id = "wings-embed-chrome-hide";
  style.textContent = B.chromeCss;
  target.appendChild(style);
}

function normalizeRoute(raw) {
  var s = String(raw || "").trim();
  if (s.charAt(0) === "#") { s = s.slice(1); }
  if (!s) { return "/"; }
  return s.charAt(0) === "/" ? s : "/" + s;
}

function splitRoute(route) {
  var q = route.indexOf("?");
  if (q === -1) { return { path: route, search: "" }; }
  return { path: route.slice(0, q) || "/", search: route.slice(q) };
}

function isSecondaryPath(path) {
  for (var i = 0; i < SECONDARY_PREFIXES.length; i += 1) {
    var p = SECONDARY_PREFIXES[i];
    if (path === p || path.indexOf(p + "/") === 0) { return true; }
  }
  return false;
}

function notifyHashRouter(oldUrl, newUrl) {
  if (typeof window.dispatchEvent !== "function") { return; }
  try {
    var pop = typeof PopStateEvent === "function"
      ? new PopStateEvent("popstate", { state: window.history ? window.history.state : null })
      : (typeof Event === "function" ? new Event("popstate") : { type: "popstate" });
    window.dispatchEvent(pop);
  } catch (_) {}
  try {
    var hc = typeof HashChangeEvent === "function"
      ? new HashChangeEvent("hashchange", { oldURL: oldUrl, newURL: newUrl })
      : (typeof Event === "function" ? new Event("hashchange") : { type: "hashchange", oldURL: oldUrl, newURL: newUrl });
    window.dispatchEvent(hc);
  } catch (_) {}
}

function applyHash(route, replace, silent) {
  var normalized = normalizeRoute(route);
  lastRoute = normalized;
  if (typeof window.location === "undefined") { return; }
  var nextHash = "#" + normalized;
  var prevHash = typeof window.location.hash === "string" ? window.location.hash : "";
  var oldHref = typeof window.location.href === "string" ? window.location.href : prevHash;
  clearHostNav();
  hostNavigating = true;
  try {
    if (replace && origReplaceState && window.history) {
      origReplaceState.call(window.history, window.history.state, "", nextHash);
      if (!silent && prevHash !== nextHash) { notifyHashRouter(oldHref, oldHref.split("#")[0] + nextHash); }
    } else if (prevHash !== nextHash) {
      expectedHostHash = normalized;
      window.location.hash = nextHash;
    }
  } catch (_) { expectedHostHash = null; }
  hostNavigating = false;
  if (expectedHostHash !== null && typeof setTimeout === "function") { hostNavTimer = setTimeout(clearHostNav, 0); }
}

function inspectRouteChange(rawHash) {
  if (hostNavigating) { return false; }
  var route = normalizeRoute(rawHash);
  var parts = splitRoute(route);
  if (parts.path === "/") {
    sendEvt("guest.closeRequested", { source: "back" });
    return true;
  }
  if (!isSecondaryPath(parts.path)) {
    var seg = parts.path.replace(/^\/+/, "");
    var sessionId = seg.indexOf("/") === -1 && seg ? seg : null;
    sendEvt("guest.navigateToChatSession", {
      sessionId: sessionId,
      connectionId: state.connectionId,
      profile: state.profile
    });
    return true;
  }
  lastRoute = route;
  sendEvt("guest.routeChanged", {
    path: parts.path,
    search: parts.search,
    view: parts.path.slice(1).split("/")[0] || "",
    title: (typeof document !== "undefined" && document.title) ? document.title : ""
  });
  return false;
}

function extractHashFromUrl(url) {
  if (url == null) { return null; }
  var s = String(url), idx = s.indexOf("#");
  return idx === -1 ? null : s.slice(idx);
}

var origPushState = window.history && window.history.pushState;
var origReplaceState = window.history && window.history.replaceState;
if (origPushState && origReplaceState) {
  window.history.pushState = function (st, title, url) {
    var nextHash = extractHashFromUrl(url);
    if (nextHash !== null && inspectRouteChange(nextHash) && B.hideChrome) { return; }
    return origPushState.apply(this, arguments);
  };
  window.history.replaceState = function (st, title, url) {
    var nextHash = extractHashFromUrl(url);
    if (nextHash !== null && inspectRouteChange(nextHash) && B.hideChrome) { return; }
    return origReplaceState.apply(this, arguments);
  };
}

if (typeof window.addEventListener === "function") {
  var origAdd = window.addEventListener.bind(window);
  var origRemove = typeof window.removeEventListener === "function"
    ? window.removeEventListener.bind(window)
    : null;
  window.addEventListener = function (type, listener) {
    if (type === "beforeunload" && beforeUnloadSet && typeof listener === "function") {
      beforeUnloadSet.add(listener);
      syncDirtyState();
    }
    return origAdd.apply(window, arguments);
  };
  if (origRemove) {
    window.removeEventListener = function (type, listener) {
      if (type === "beforeunload" && beforeUnloadSet && typeof listener === "function") {
        beforeUnloadSet.delete(listener);
        syncDirtyState();
      }
      return origRemove.apply(window, arguments);
    };
  }
  origAdd("hashchange", function () {
    var rawHash = window.location ? window.location.hash : "";
    if (expectedHostHash !== null) {
      var matched = normalizeRoute(rawHash) === expectedHostHash;
      clearHostNav();
      if (matched) { return; }
    }
    if (inspectRouteChange(rawHash) && B.hideChrome && lastRoute && lastRoute !== "/") { applyHash(lastRoute, true, true); }
  });
  origAdd("keydown", function (ev) {
    if (!ev || ev.key !== "Escape" || ev.defaultPrevented || ev.isComposing || ev.keyCode === 229) { return; }
    ev.preventDefault();
    if (!ev.repeat && !unsavedText()) { sendEvt("guest.escapeUnhandled", {}); }
  });
}

var pendingFonts = null, fontRetryBound = false;
function applyFontConfig(f) {
  try {
    if (!f || typeof f !== "object" || Array.isArray(f) || typeof document === "undefined") { return; }
    syncHostZoom(f.uiScalePercent); var root = document.documentElement, st = root && root.style;
    if (!st || typeof st.setProperty !== "function") { pendingFonts = f; if (!root && !fontRetryBound && typeof document.addEventListener === "function") { fontRetryBound = true; document.addEventListener("DOMContentLoaded", function () { fontRetryBound = false; var pf = pendingFonts; pendingFonts = null; if (pf) { applyFontConfig(pf); } }, { once: true }); } return; }
    pendingFonts = null;
    if (Object.prototype.hasOwnProperty.call(f, "chosenFamily")) { var fam = typeof f.chosenFamily === "string" ? f.chosenFamily.trim() : ""; if (fam) { st.setProperty("--dt-font-chosen", fam); } else if ((f.chosenFamily === null || typeof f.chosenFamily === "string") && typeof st.removeProperty === "function") { st.removeProperty("--dt-font-chosen"); } }
    if (typeof f.chatTextScale === "number" && isFinite(f.chatTextScale) && f.chatTextScale > 0) { st.setProperty("--chat-text-scale", String(f.chatTextScale)); st.setProperty("--chat-text-scale-relative", String(f.chatTextScale / 1.1)); }
    if (typeof f.uiScalePercent === "number" && isFinite(f.uiScalePercent) && f.uiScalePercent > 0) { var z = Math.round(Math.min(516, Math.max(19, f.uiScalePercent))) / 100; st.setProperty("--browser-ui-scale", String(z)); st.zoom = z === 1 ? "" : String(z); } else { st.zoom = ""; }
  } catch (_) {}
}
function receiveFromHost(raw) {
  var msg = raw;
  if (typeof msg === "string") {
    try { msg = JSON.parse(msg); } catch (_) { return; }
  }
  if (!msg || typeof msg !== "object") { return; }
  if (msg.kind === "res" && msg.id != null) {
    settlePending(String(msg.id), Boolean(msg.ok), msg.payload, msg.error);
    return;
  }
  var p = msg.payload || {};
  switch (msg.type) {
    case "host.apiResponse": if (p.id != null) { settlePending(String(p.id), Boolean(p.ok), p.body, p.error); } break;
    case "host.bridgeResponse": if (p.id != null) { settlePending(String(p.id), Boolean(p.ok), p.payload, p.error); } break;
    case "host.init":
      if (p.theme) {
        state.theme = p.theme;
        if (p.theme.accent) { state.accent = p.theme.accent; }
        seedBootPalette(p.theme);
      }
      if (p.scope) {
        state.connectionId = p.scope.connectionId || state.connectionId;
        state.profile = p.scope.profile || state.profile;
        state.sessionId = p.scope.activeSessionId || null;
        state.gatewayDisplayUrl = p.scope.gatewayDisplayUrl || "";
      }
      if (p.uiPreferences && typeof p.uiPreferences === "object") {
        snapshot = normalizeSnapshot(p.uiPreferences, state.theme, state.accent, null);
        emitListeners(uiPrefListeners, snapshot);
      }
      if (p.fonts) { applyFontConfig(p.fonts); }
      if (p.pluginDecisions) { hydratePluginDecisions(p.pluginDecisions); }
      if (p.route) { applyHash(p.route, true); }
      break;
    case "host.navigate": if (p.to) { applyHash(p.to, Boolean(p.replace)); } break;
    case "host.themeChanged":
      state.theme = p;
      if (p.accent) { state.accent = p.accent; }
      seedBootPalette(p);
      snapshot = normalizeSnapshot(null, state.theme, state.accent, snapshot);
      emitListeners(uiPrefListeners, snapshot);
      break;
    case "host.accentChanged":
      if (p.accent) { state.accent = p.accent; }
      syncRootAttrs(state.theme, state.accent);
      snapshot = normalizeSnapshot(null, state.theme, state.accent, snapshot, true);
      emitListeners(uiPrefListeners, snapshot);
      break;
    case "host.scopeChanged":
      if (p.connectionId) { state.connectionId = p.connectionId; }
      if (p.profile) { state.profile = p.profile; }
      state.sessionId = p.activeSessionId || null;
      if (typeof p.gatewayDisplayUrl === "string") { state.gatewayDisplayUrl = p.gatewayDisplayUrl; }
      emitListeners(connListeners, p);
      break;
    case "host.authRotated": case "host.connectionChanged":
    case "host.connectionsChanged":
      emitListeners(connListeners, p);
      break;
    case "host.nativeEvent": emitListeners(nativeListeners[p.name] || [], p.detail); break;
    case "host.defaultProfileChanged": emitListeners(defaultProfileListeners, p.route || null, p.change); break;
    case "host.fontConfig": applyFontConfig(p); break;
    case "host.uiPreferencesChanged":
      if (p.snapshot && typeof p.snapshot === "object") {
        snapshot = normalizeSnapshot(p.snapshot, state.theme, state.accent, null);
        emitListeners(uiPrefListeners, snapshot);
      }
      break;
    case "host.visibilityChanged": setPageVisible(Boolean(p.visible)); break;
    case "host.focus":
      try {
        if (typeof document !== "undefined" && document.body && document.body.focus) {
          document.body.focus();
        }
      } catch (_) {}
      break;
    case "host.queryDirty": {
      var reqId = msg.id || p.id;
      var reasons = dirtyReasons();
      if (reqId != null) {
        sendRes(reqId, true, {
          dirty: reasons.length > 0,
          reasons: reasons,
          inFlightWrites: inFlightWrites,
          activeTerminals: 0
        });
      }
      break;
    }
    case "host.prepareEvict": {
      try { if (typeof Event === "function" && typeof window.dispatchEvent === "function") { window.dispatchEvent(new Event("pagehide")); } } catch (_) {}
      var evictId = msg.id || p.id; if (evictId != null) { sendRes(evictId, true, { ok: true, flushed: true }); }
      break;
    }
    case "host.ping": {
      var pingId = msg.id || p.id;
      if (pingId != null) { sendRes(pingId, true, { seq: p.seq }); }
      break;
    }
    default:
      handlePluginHostEvent(msg.type, p);
      break;
  }
}

var recvDesc = { value: receiveFromHost, configurable: true, writable: false, enumerable: false };
Object.defineProperty(window, "__wingsRecv", recvDesc);
Object.defineProperty(window, "__wingsReceive", recvDesc);
if (window.chrome && window.chrome.webview && typeof window.chrome.webview.addEventListener === "function") {
  window.chrome.webview.addEventListener("message", function (ev) {
    receiveFromHost(ev ? ev.data : null);
  });
}

var uiPreferences = {
  get snapshot() { return snapshot; },
  read: function () {
    return bridgeCall("uiPreferences.read", []).then(
      function (res) {
        if (res && typeof res.exists === "boolean" && res.values && typeof res.values === "object") {
          snapshot = normalizeSnapshot(res, state.theme, state.accent, snapshot);
        }
        return snapshot;
      },
      function () { return snapshot; }
    );
  },
  write: function (payload) {
    if (payload && typeof payload === "object") {
      var nextValues = Object.assign({}, snapshot.values);
      var incoming = (payload.values && typeof payload.values === "object" && !Array.isArray(payload.values))
        ? payload.values
        : null;
      if (incoming) {
        var isSeed = Boolean(payload.seed);
        var keys = Object.keys(incoming);
        for (var i = 0; i < keys.length; i += 1) {
          var k = keys[i];
          if (isUnsafeKey(k)) { continue; }
          if (isSeed && Object.prototype.hasOwnProperty.call(nextValues, k)) { continue; }
          var v = incoming[k];
          if (v === null || v === undefined) { delete nextValues[k]; }
          else { nextValues[k] = String(v); }
        }
      }
      var nextSnap = {
        exists: true,
        revision: (typeof snapshot.revision === "number" ? snapshot.revision : 0) + 1,
        values: nextValues
      };
      if (snapshot.generation !== undefined) { nextSnap.generation = snapshot.generation; }
      snapshot = nextSnap;
    }
    return bridgeCall("uiPreferences.write", [payload]).then(
      function (res) {
        if (res && typeof res.exists === "boolean" && res.values && typeof res.values === "object") {
          snapshot = normalizeSnapshot(res, state.theme, state.accent, null);
        }
        return snapshot;
      },
      function () { return snapshot; }
    );
  },
  onChanged: function (cb) { return addListener(uiPrefListeners, cb); }
};"###;

// Optional keys Wings lacks stay out; `tests/embed_bridge_contract.rs` asserts the exact set.
const BOOTSTRAP_JS_TAIL: &str = r###"var hermesDesktop = setupDesktop(libraryDesktop(quietDesktop(nativeDesktop(buildHermesDesktop()))));

Object.defineProperty(window, "hermesDesktop", {
  value: hermesDesktop,
  configurable: true,
  writable: false,
  enumerable: true
});

function applyBootRoot() {
  if (bootRootSeeded || typeof document === "undefined" || !document.documentElement) { return false; }
  seedBootPalette(state.theme);
  injectChromeCss();
  return true;
}
if (!applyBootRoot()) {
  seedBootPalette(state.theme);
  if (typeof document !== "undefined" && typeof MutationObserver === "function") {
    try { bootObserver = new MutationObserver(applyBootRoot); bootObserver.observe(document, { childList: true }); }
    catch (_) { bootObserver = null; }
  }
}

if (typeof document !== "undefined") {
  var onReady = function () {
    if (!applyBootRoot()) { syncRootAttrs(state.theme, state.accent); injectChromeCss(); }
    sendEvt("guest.ready", { bootMs: Math.max(0, Date.now() - bootStart), route: lastRoute });
  };
  if (document.readyState === "loading" && typeof document.addEventListener === "function") {
    document.addEventListener("DOMContentLoaded", onReady, { once: true });
  } else if (typeof Promise !== "undefined") {
    Promise.resolve().then(onReady);
  } else {
    onReady();
  }
}"###;
