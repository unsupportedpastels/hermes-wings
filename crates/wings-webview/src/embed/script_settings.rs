//! Settings-side `window.hermesDesktop` methods backed by native code: editing
//! verbs, Hermes Cloud, attachment size, updates, uninstall, backend restart,
//! link titles and presence. Interpolated by [`super::script`] ahead of
//! `script_stubs`, which spreads [`buildSettingsBridge`] over its own object.

pub(super) const SETTINGS_BRIDGE_JS: &str = r###"var EDIT_COMMANDS = ["undo", "cut", "copy", "paste", "selectAll"];
var READ_MAX_DEFAULT_MB = 16;
var readMaxBytes = READ_MAX_DEFAULT_MB * 1048576;
var presenceListeners = [];
var presenceTimer = null;
var presenceLast = null;
var presenceSentAt = 0;
var presenceSeq = 0;

// A gesture the page answers with its own menu is stopped, never cancelled, so
// the system webview would open its menu on top. Cancel exactly those.
window.addEventListener("contextmenu", function (event) {
  var stop = event.stopPropagation;
  event.stopPropagation = function () { event.preventDefault(); return stop.call(event); };
}, true);

function hostCall(method, args, validate, timeoutMs) {
  return bridgeCall(method, args, timeoutMs).then(function (r) {
    if (isUnsupportedEmbed(r)) { throw unsupportedError(method); }
    if (r && typeof r === "object" && typeof r.bridgeError === "string") {
      var err = new Error(r.bridgeError);
      if (r.code) { err.code = String(r.code); }
      throw err;
    }
    if (validate && !(r && typeof r === "object" && validate(r))) { throw new Error(method + " failed"); }
    return r;
  });
}
function hasSignedIn(r) { return typeof r.signedIn === "boolean"; }
function hasMaxMb(r) { return isFinite(r.maxMb) && isFinite(r.maxBytes); }
function keepReadMax(r) { readMaxBytes = Number(r.maxBytes); return r; }
function dataUrlTooLarge(dataUrl) {
  var comma = dataUrl.indexOf(",");
  var size = dataUrl.length - comma - 1;
  if (/;base64$/i.test(dataUrl.slice(0, comma))) {
    var pad = dataUrl.slice(-2) === "==" ? 2 : (dataUrl.slice(-1) === "=" ? 1 : 0);
    size = Math.floor(size / 4) * 3 - pad;
  }
  return size > readMaxBytes;
}

function presenceUnknown() {
  return { system: false, idleSeconds: null, locked: false, suspended: false, seq: presenceSeq, sampledAt: Date.now() };
}
function readPresence() {
  return safeBridge("presence.get", [], function () { return { idleSeconds: null }; }, function (r) {
    return Boolean(r && typeof r === "object" && "idleSeconds" in r);
  }).then(function (r) {
    var out = presenceUnknown();
    if (typeof r.idleSeconds === "number" && isFinite(r.idleSeconds) && r.idleSeconds >= 0) {
      out.system = true; out.idleSeconds = r.idleSeconds;
    }
    return out;
  });
}
function presenceVisible() { return typeof document === "undefined" || document.visibilityState !== "hidden"; }
function schedulePresence(ms) {
  if (presenceTimer) { clearTimeout(presenceTimer); presenceTimer = null; }
  if (!presenceListeners.length || !presenceVisible()) { return; }
  presenceTimer = setTimeout(function () {
    presenceTimer = null;
    readPresence().then(function (next) {
      // No system clock here: the page keeps its own pointer and key clock.
      if (!next.system) { return; }
      var flipped = !presenceLast || (presenceLast.idleSeconds < 60) !== (next.idleSeconds < 60);
      if (flipped || Date.now() - presenceSentAt >= 45000) {
        presenceSeq += 1; next.seq = presenceSeq;
        presenceLast = next; presenceSentAt = Date.now();
        emitListeners(presenceListeners, next);
      }
      schedulePresence(15000);
    });
  }, ms);
}
if (typeof document !== "undefined" && typeof document.addEventListener === "function") {
  document.addEventListener("visibilitychange", function () { schedulePresence(0); });
}

if (typeof nativeListeners === "object" && nativeListeners) {
  (nativeListeners["wings.settingsCacheUpdated"] = nativeListeners["wings.settingsCacheUpdated"] || []).push(function (detail) {
    try {
      if (typeof CustomEvent === "function" && typeof window.dispatchEvent === "function") {
        window.dispatchEvent(new CustomEvent("wings:settings-cache-updated", { detail: detail || {} }));
      }
    } catch (_) {}
  });
}
Object.defineProperty(window, "__wingsSettings", {
  value: {
    preview: function (path, profile, connectionId) {
      var arg = { path: String(path || ""), profile: profile == null ? null : String(profile), connectionId: connectionId == null ? null : String(connectionId) };
      return bridgeCall("settings.preview", [arg], 500).then(function (r) {
        return r && typeof r === "object" && r.ok === true && "data" in r ? r.data : null;
      }, function () { return null; });
    },
    prefetch: function (route, profile, connectionId) {
      var arg = { route: String(route || ""), profile: profile == null ? null : String(profile), connectionId: connectionId == null ? null : String(connectionId) };
      return bridgeCall("settings.prefetch", [arg], 500).catch(function () { return null; });
    }
  },
  configurable: true,
  writable: false,
  enumerable: false
});

function buildSettingsBridge() {
  return {
    contextMenuEdit: function (command) {
      var name = String(command);
      if (EDIT_COMMANDS.indexOf(name) === -1) { return Promise.reject(new Error("Unknown edit command")); }
      return hostCall("contextMenuEdit", [name]).then(function () {});
    },
    dataUrlReadMax: {
      get: function () { return hostCall("dataUrlReadMax.get", [], hasMaxMb).then(keepReadMax); },
      set: function (maxMb) { return hostCall("dataUrlReadMax.set", [Number(maxMb)], hasMaxMb).then(keepReadMax); }
    },
    fetchLinkTitle: function (url) {
      return safeBridge("fetchLinkTitle", [url == null ? "" : String(url)], function () { return ""; }, isStr, 20000);
    },
    recycleBackend: function (profile) {
      return hostCall("recycleBackend", [profile == null ? null : String(profile)], hasOk, 130000);
    },
    presence: {
      get: function () { return readPresence().then(function (r) { presenceLast = r; presenceSentAt = Date.now(); return r; }); },
      onChange: function (cb) {
        var off = addListener(presenceListeners, cb);
        if (!presenceTimer) { schedulePresence(15000); }
        return function () { off(); if (!presenceListeners.length) { schedulePresence(0); } };
      }
    },
    cloud: {
      status: function () { return hostCall("cloud.status", [], hasSignedIn); },
      login: function () { return hostCall("cloud.login", [], hasSignedIn, 0); },
      cancelLogin: function () { return hostCall("cloud.cancelLogin", [], function (r) { return typeof r.cancelled === "boolean"; }); },
      loginUrl: function () { return hostCall("cloud.loginUrl", [], function (r) { return "url" in r; }); },
      // Never rejects: a page in the middle of signing out reads `ok` and `error`.
      logout: function () {
        var fail = function (e) { return { ok: false, portalBaseUrl: "", signedIn: false, error: e || "cloud_logout_failed" }; };
        return bridgeCall("cloud.logout", [], 60000).then(function (r) {
          return r && typeof r === "object" && hasSignedIn(r) ? r : fail(r && r.error ? String(r.error) : "");
        }, function (err) { return fail(errMessage(err, "")); });
      },
      discover: function () { return hostCall("cloud.discover", [], function (r) { return Array.isArray(r.agents); }, 90000); },
      agentSignIn: function (dashboardUrl, agentId) {
        var args = [dashboardUrl == null ? "" : String(dashboardUrl)];
        if (agentId != null) { args.push(String(agentId)); }
        return hostCall("cloud.agentSignIn", args, function (r) { return typeof r.connected === "boolean"; }, 150000);
      }
    },
    updates: {
      check: function () { return hostCall("updates.check", [], function (r) { return typeof r.supported === "boolean"; }); },
      apply: function () { return hostCall("updates.apply", [], hasOk); },
      onProgress: noopSub, onStatus: noopSub
    },
    uninstall: {
      summary: function () { return hostCall("uninstall.summary", [], function (r) { return typeof r.code_removal_allowed === "boolean"; }); },
      run: function () { return hostCall("uninstall.run", [], hasOk); },
      openAppsSettings: function () { return hostCall("uninstall.openAppsSettings", []).then(function () {}); }
    }
  };
}
"###;

#[cfg(test)]
#[path = "script_settings_tests.rs"]
mod tests;
