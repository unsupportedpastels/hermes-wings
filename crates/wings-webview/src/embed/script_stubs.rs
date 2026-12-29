//! `window.hermesDesktop` bridge object and safe stub definitions appended to
//! the `AtDocumentStart` bootstrap script built by [`super::script`].
//!
//! Mirrors the Hermes Desktop `519585b` `global.d.ts` and
//! `browser-bridge-stubs.ts` contracts so every boot and secondary-surface call
//! receives the expected return shape without throwing `TypeError`s or hanging.

pub(super) const BRIDGE_STUBS_JS: &str = r###"function normalizeGatewayWsResult(res) {
  if (typeof res === "string") { return { ok: true, wsUrl: res }; }
  if (res && res.ok === true && typeof res.wsUrl === "string") {
    var okOut = { ok: true, wsUrl: res.wsUrl };
    if (Array.isArray(res.protocols)) { okOut.protocols = res.protocols.slice(); }
    return okOut;
  }
  var out = { ok: false, error: (res && res.error) ? String(res.error) : "ws_ticket_unavailable" };
  if (res && res.needsOauthLogin) { out.needsOauthLogin = true; }
  return out;
}

function connectionsRegistry(res) { if (!res || !Array.isArray(res.connections)) { throw new Error("connections.list failed"); } return res; }
function defaultAgentRoster() { return { agents: [], primaryConnectionId: state.connectionId || "local", sources: [] }; }
function isUnsupportedEmbed(res) { return Boolean(res && typeof res === "object" && res.ok === false && res.error === "unsupported_in_native_embed"); }
function unsupportedError(name) { var err = new Error("Unsupported in embedded Portal: " + name); err.code = "unsupported_in_native_embed"; return err; }
function askWindow(m, args) { return safeBridge(m, args, function () { return { ok: false, error: "unavailable" }; }, hasOk); }
function errMessage(err, fallback) { return (err && err.message) ? String(err.message) : fallback; }
function isStr(r) { return typeof r === "string"; } function isBool(r) { return typeof r === "boolean"; }
function hasMode(r) { return typeof r.mode === "string"; } function hasRegistry(r) { return Boolean(r.registry && typeof r.registry === "object"); }
function hasEnabled(r) { return typeof r.enabled === "boolean"; } function hasPath(r) { return typeof r.path === "string"; } function hasOk(r) { return typeof r.ok === "boolean"; }
function bridgeOkFlag(m, args, ret) {
  return bridgeCall(m, args).then(function (r) {
    if (r === true || (r && r.ok === true)) { return ret; }
    if (isUnsupportedEmbed(r)) { throw unsupportedError(m); }
    var e = new Error((r && (r.message || r.error)) ? String(r.message || r.error) : (m + " failed"));
    if (r && r.error) { e.code = String(r.error); } throw e;
  });
}
function bytesToBase64(data) {
  if (typeof btoa !== "function" || typeof ArrayBuffer !== "function" || typeof Uint8Array !== "function" || !data) { return ""; }
  var u8 = (data instanceof ArrayBuffer) ? new Uint8Array(data) : (ArrayBuffer.isView(data) ? new Uint8Array(data.buffer, data.byteOffset, data.byteLength) : null);
  if (!u8 || !u8.byteLength || u8.byteLength > 2621440) { return ""; }
  var parts = []; for (var i = 0; i < u8.byteLength; i += 4096) { parts.push(String.fromCharCode.apply(null, u8.subarray(i, i + 4096))); }
  return btoa(parts.join(""));
}
var MAX_BRIDGE_WRITE_BYTES = 4193280;
function utf8ByteLen(s) {
  if (typeof TextEncoder === "function") { return new TextEncoder().encode(s).length; }
  for (var n = 0, i = 0; i < s.length; i += 1) { var c = s.charCodeAt(i), hi = c >= 0xd800 && c <= 0xdbff && i + 1 < s.length && s.charCodeAt(i + 1) >= 0xdc00 && s.charCodeAt(i + 1) <= 0xdfff; n += c < 0x80 ? 1 : (c < 0x800 ? 2 : (hi ? (i += 1, 4) : 3)); }
  return n;
}
function writeTextFileGuarded(p, text) {
  var args = [p == null ? "" : String(p), text == null ? "" : String(text)], tooBig = args[0].length + args[1].length > MAX_BRIDGE_WRITE_BYTES;
  if (!tooBig) { try { var id = "wreq-" + reqTag + "-" + (reqSeq + 1), wire = JSON.stringify({ v: B.bridgeVersion, kind: "req", id: id, type: "guest.bridge", payload: { method: "writeTextFile", args: args, id: id } }); tooBig = wire.length > MAX_BRIDGE_WRITE_BYTES || utf8ByteLen(wire) > MAX_BRIDGE_WRITE_BYTES; } catch (_) { tooBig = true; } }
  if (tooBig) { var e = new Error("File exceeds maximum bridge payload size"); e.code = "payload_too_large"; return Promise.reject(e); }
  return bridgeMutation("writeTextFile", args, hasPath);
}
var EMBED_LS_KEYS = ["hermes.desktop.embed-mode", "hermes.desktop.embed-allowed"], embedAuthDepth = 0;
function isFullSnap(r) { return Boolean(r && typeof r === "object" && !Array.isArray(r) && r.exists === true && r.values && typeof r.values === "object" && !Array.isArray(r.values)); }
function syncEmbedLsKey(k, v, rm) {
  try {
    var ls = typeof window.localStorage !== "undefined" && window.localStorage; if (!ls) { return; }
    if (typeof v === "string") { if (typeof ls.getItem === "function" && ls.getItem(k) === v) { return; } if (origStorageSetItem) { origStorageSetItem.call(ls, k, v); } else if (typeof ls.setItem === "function") { ls.setItem(k, v); } }
    else if (rm && typeof ls.removeItem === "function" && (typeof ls.getItem !== "function" || ls.getItem(k) !== null)) { ls.removeItem(k); }
  } catch (_) {}
}
function hydrateEmbedPrefs(raw, forceAuth) {
  var src = (raw && typeof raw === "object" && !Array.isArray(raw)) ? (raw.values && typeof raw.values === "object" && !Array.isArray(raw.values) ? raw.values : raw) : null;
  if (src) { for (var auth = Boolean(forceAuth || embedAuthDepth > 0), i = 0; i < EMBED_LS_KEYS.length; i += 1) { syncEmbedLsKey(EMBED_LS_KEYS[i], ownProp(src, EMBED_LS_KEYS[i]), auth); } }
}
var origReceiveFromHost = receiveFromHost;
receiveFromHost = function (raw) {
  var m = raw; if (typeof m === "string") { try { m = JSON.parse(m); } catch (_) { m = null; } }
  var p = (m && typeof m === "object" && m.kind !== "res") ? m.payload : null, auth = Boolean(p && typeof p === "object" && ((m.type === "host.init" && p.uiPreferences && typeof p.uiPreferences === "object") || (m.type === "host.uiPreferencesChanged" && p.snapshot && typeof p.snapshot === "object")));
  if (auth) { embedAuthDepth += 1; } try { return origReceiveFromHost(raw); } finally { if (auth) { embedAuthDepth -= 1; } }
};
var nextRecvDesc = { value: receiveFromHost, configurable: true, writable: false, enumerable: false }; Object.defineProperty(window, "__wingsRecv", nextRecvDesc); Object.defineProperty(window, "__wingsReceive", nextRecvDesc);
var origUiPrefWrite = uiPreferences.write;
uiPreferences.write = function (payload) {
  var inc = (payload && typeof payload === "object" && payload.values && typeof payload.values === "object" && !Array.isArray(payload.values)) ? payload.values : null;
  if (inc) { for (var isSeed = Boolean(payload.seed), i = 0; i < EMBED_LS_KEYS.length; i += 1) { var k = EMBED_LS_KEYS[i]; if (!Object.prototype.hasOwnProperty.call(inc, k) || (isSeed && snapshot && snapshot.values && Object.prototype.hasOwnProperty.call(snapshot.values, k))) { continue; } var v = inc[k], del = v === null || v === undefined; syncEmbedLsKey(k, del ? null : String(v), del); } }
  return origUiPrefWrite.call(uiPreferences, payload).then(function (snap) { if (snap && snap.values && inc) { hydrateEmbedPrefs(snap, false); } return snap; });
};
if (snapshot && snapshot.values) { hydrateEmbedPrefs(snapshot, isFullSnap(B.uiPreferencesSnapshot)); } addListener(uiPrefListeners, hydrateEmbedPrefs);

function mergeDefaults(base, src) {
  var keys = Object.keys(src);
  for (var i = 0; i < keys.length; i += 1) {
    var k = keys[i];
    if (!isUnsafeKey(k) && src[k] !== undefined) { base[k] = src[k]; }
  }
  return base;
}

function runSelectPaths(options) {
  return sendReq("guest.dialog", { op: "selectPaths", options: options || {} }, 0).then(
    function (r) {
      var list = Array.isArray(r) ? r : (r && r.ok === true && !r.canceled && Array.isArray(r.paths) ? r.paths : []);
      return list.filter(function (p) { return typeof p === "string"; });
    },
    function () { return []; }
  );
}

function safeBridge(method, args, fallback, validate, timeoutMs) {
  return bridgeCall(method, args, timeoutMs).then(
    function (res) { return (!isUnsupportedEmbed(res) && validate(res)) ? res : fallback(); },
    fallback
  );
}

function bridgeMutation(method, args, validate, timeoutMs) {
  return bridgeCall(method, args, timeoutMs).then(function (res) {
    if (isUnsupportedEmbed(res)) { throw unsupportedError(method); }
    if (res && typeof res === "object" && res.ok === false) {
      var err = new Error(String(res.message || res.error || (method + " failed")));
      if (res.error) { err.code = String(res.error); }
      if (res.sshError) { err.sshError = String(res.sshError); }
      throw err;
    }
    if (validate && (!res || typeof res !== "object" || !validate(res))) {
      throw new Error(method + " failed");
    }
    return res;
  });
}

function normalizeTestResult(res, baseUrl) {
  if (!isUnsupportedEmbed(res) && res && typeof res === "object" && (typeof res.ok === "boolean" || typeof res.reachable === "boolean")) {
    return res;
  }
  var out = {
    ok: false,
    reachable: false,
    error: isUnsupportedEmbed(res)
      ? "unsupported_in_native_embed"
      : ((res && (res.error || res.message)) ? String(res.error || res.message) : "connection_test_failed")
  };
  if (baseUrl !== undefined) { out.baseUrl = baseUrl; out.version = null; }
  return out;
}

var zoomPercent = 100;
var zoomLevel = 0;
function syncHostZoom(percent) {
  var next = (typeof percent === "number" && isFinite(percent) && percent > 0)
    ? Math.round(Math.min(516, Math.max(19, percent)))
    : 100;
  if (next === zoomPercent) { return; }
  zoomPercent = next;
  zoomLevel = Math.log(zoomPercent / 100) / Math.log(1.2);
  emitListeners(zoomListeners, { level: zoomLevel, percent: zoomPercent });
}

function readyBootProgress() {
  return { error: null, fakeMode: false, message: "Ready", phase: "runtime.ready", progress: 100, running: false, timestamp: Date.now() };
}
function readyBootstrapState() {
  return { active: false, bundled: false, completedAt: Date.now(), error: null, log: [], manifest: null, setupChoice: null, stages: {}, startedAt: null, unsupportedPlatform: null };
}

function buildHermesDesktop() {
  var platform = String(B.platform || "linux");
  return Object.assign({
    glassSupported: Boolean(B.windowSupport && B.windowSupport.glass),
    translucencySupported: Boolean(B.windowSupport && B.windowSupport.fade),
    localModelsEnabled: Boolean(B.localModelsEnabled),
    windowControls: { custom: false, minimize: function () {}, toggleMaximize: function () {}, close: function () {} },
    api: function (request) {
      var req = (request && typeof request === "object") ? Object.assign({}, request) : {};
      if (req.profile !== undefined && req.profile !== null) { req.profile = String(req.profile); }
      if (req.connectionId !== undefined && req.connectionId !== null) {
        req.connectionId = String(req.connectionId);
      }
      var method = req.method ? String(req.method).toUpperCase() : "GET";
      var passive = req.passive === true;
      var rawPath = typeof req.path === "string" ? req.path.trim().split(/[?#]/)[0] : "";
      if (method === "POST" && rawPath === "/api/webapp/experiments/evaluate" &&
          req.connectionId && req.connectionId.trim() === "local" &&
          String(state.connectionId || "local").trim() !== "local") {
        return Promise.reject(Object.assign(new Error("local connection required"), { code: "local_only", status: 404 }));
      }
      var isWrite = method !== "GET" && method !== "HEAD" && !passive;
      var rt = Number(req.timeoutMs), timeoutMs = (isFinite(rt) && rt > 0) ? Math.min(rt, 2147483647) : 60000;
      if (isWrite) { inFlightWrites += 1; syncDirtyState(); }
      return sendReq("guest.api", { request: req }, timeoutMs).then(
        function (res) {
          if (isWrite) { textWasSaved(req.body); inFlightWrites = Math.max(0, inFlightWrites - 1); syncDirtyState(); }
          return res;
        },
        function (err) {
          if (isWrite) { inFlightWrites = Math.max(0, inFlightWrites - 1); syncDirtyState(); }
          throw err;
        }
      );
    },
    getConnection: function (profile, opts) {
      var p = (profile === undefined) ? null : profile;
      var o = (opts && typeof opts === "object") ? opts : {};
      return bridgeCall("getConnection", [p, o]).then(function (r) { return noteMainConnection(p, r); });
    },
    getConnectionConfig: function (profile) {
      var p = (profile === undefined) ? null : profile;
      var defaults = function () {
        return {
          envOverride: false, mode: "local", profile: p, remoteAuthMode: "token",
          remoteOauthConnected: false, remoteTokenPreview: null, remoteTokenSet: false,
          secureTokenStorage: false, remoteTokenPlainText: false, remoteUrl: "",
          cloudOrg: "", sshHost: "", sshUser: "", sshPort: null, sshKeyPath: "",
          sshRemoteHermesPath: "", sshRemoteProfile: "", launcher: null
        };
      };
      return safeBridge("getConnectionConfig", [p], defaults, function (r) {
        return Boolean(r && typeof r === "object" && hasMode(r));
      }).then(function (res) { return mergeDefaults(defaults(), res); });
    },
    getConnectionFor: function (target) {
      return bridgeCall("getConnectionFor", [(target && typeof target === "object") ? target : {}]);
    },
    getGatewayWsUrl: function (profile, options) {
      if (options && options.signal && options.signal.aborted) {
        return Promise.resolve({ ok: false, error: "aborted" });
      }
      var prof = (typeof profile === "string" && profile.length > 0) ? profile : state.profile;
      return sendReq("guest.mintWsTicket", {
        socket: "gateway",
        connectionId: state.connectionId,
        profile: prof
      }, 15000).then(normalizeGatewayWsResult, function (err) {
        return { ok: false, error: (err && err.message) ? String(err.message) : "ws_ticket_unavailable" };
      });
    },
    getGatewayWsUrlFor: function (target, options) {
      if (options && options.signal && options.signal.aborted) {
        return Promise.resolve({ ok: false, error: "aborted" });
      }
      var t = (target && typeof target === "object") ? target : {};
      var prof = (typeof t.profile === "string" && t.profile.length > 0) ? t.profile : state.profile;
      return sendReq("guest.mintWsTicket", {
        socket: "gateway",
        connectionId: t.connectionId || state.connectionId,
        profile: prof
      }, 15000).then(normalizeGatewayWsResult, function (err) {
        return { ok: false, error: (err && err.message) ? String(err.message) : "ws_ticket_unavailable" };
      });
    },
    getPluginWsUrl: function (target) {
      var t = (target && typeof target === "object") ? target : {};
      var prof = (typeof t.profile === "string" && t.profile.length > 0) ? t.profile : state.profile;
      return sendReq("guest.mintWsTicket", {
        socket: "plugin",
        connectionId: t.connectionId || state.connectionId,
        profile: prof,
        pluginId: t.pluginId != null ? String(t.pluginId) : "",
        path: t.path != null ? String(t.path) : undefined
      }, 15000).then(function (res) {
        if (res && res.refused === "permission") { return { refused: "permission" }; }
        if (!res || res.ok === false || typeof res.wsUrl !== "string" || !res.wsUrl) { return null; }
        if (Array.isArray(res.protocols) && res.protocols.length > 0) {
          return { url: res.wsUrl, protocols: res.protocols.slice() };
        }
        return res.wsUrl;
      }, function () { return null; });
    },
    getAgentRoster: function () {
      return safeBridge("getAgentRoster", [], defaultAgentRoster, function (r) {
        return Boolean(r && typeof r === "object" && Array.isArray(r.agents) && Array.isArray(r.sources));
      });
    },
    getProfileRoutes: function (profiles, connectionId) {
      var list = Array.isArray(profiles) ? profiles : [];
      var conn = connectionId === undefined ? null : connectionId;
      return safeBridge("getProfileRoutes", [list, conn], function () { return []; }, Array.isArray);
    },
    revalidateConnection: function (opts) {
      var arg = (opts && typeof opts === "object") ? opts : {};
      return safeBridge("revalidateConnection", [arg], function () {
        return { ok: false, rebuilt: false };
      }, function (r) {
        return Boolean(r && typeof r === "object" && typeof r.ok === "boolean" && typeof r.rebuilt === "boolean");
      });
    },
    getVersion: function (scope) {
      var fallback = function () {
        return {
          appVersion: String(B.appVersion || "0.0.0"), backendVersion: "",
          electronVersion: "0.0.0", nodeVersion: "0.0.0", platform: platform, hermesRoot: ""
        };
      };
      var args = (scope && typeof scope === "object") ? [scope] : [];
      return safeBridge("getVersion", args, fallback, function (r) {
        return Boolean(r && typeof r === "object" && typeof r.appVersion === "string");
      }).then(function (r) { return mergeDefaults(fallback(), r); });
    },
    getSyncStatus: function () { return Promise.resolve(null); },
    getRemoteDisplayReason: function () { return Promise.resolve(null); },
    getSecretStorageEncryption: function () {
      return safeBridge("getSecretStorageEncryption", [], function () { return { on: false }; }, function (r) {
        return Boolean(r && typeof r === "object" && typeof r.on === "boolean");
      });
    },
    setSecretStorageEncryption: function (on) {
      return bridgeMutation("setSecretStorageEncryption", [on === true], function (r) { return typeof r.on === "boolean"; });
    },
    onBackendExit: noopSub,
    onConnectionApplied: function (cb) { return addListener(connListeners, cb); },
    onFocusSession: function (cb) { return addListener(focusSessionListeners, cb); },
    claimAmbientCue: function () { return Promise.resolve(true); },
    sanitizeWorkspaceCwd: function (cwd) {
      return safeBridge("sanitizeWorkspaceCwd", [cwd == null ? null : String(cwd)], function () { return { cwd: cwd ? String(cwd) : "", sanitized: false }; }, function (r) { return Boolean(r && typeof r === "object" && typeof r.cwd === "string" && typeof r.sanitized === "boolean"); });
    },
    getPathForFile: function () { return ""; },
    normalizePreviewTarget: function () { return Promise.resolve(null); },
    requestMicrophoneAccess: function () {
      return bridgeCall("requestMicrophoneAccess", []).then(function (r) {
        if (isBool(r)) { return r; }
        var md = r && r.delegateToMedia === true && typeof navigator !== "undefined" && navigator.mediaDevices;
        if (md && typeof md.getUserMedia === "function") {
          return md.getUserMedia({ audio: true }).then(function (s) {
            if (s && typeof s.getTracks === "function") { s.getTracks().forEach(function (t) { try { t.stop(); } catch (_) {} }); }
            return true;
          }, function () { return false; });
        }
        return false;
      }, function () { return false; });
    },
    saveImageBuffer: function (data, ext, name) {
      var u8 = (typeof ArrayBuffer === "function" && typeof Uint8Array === "function" && data)
        ? (data instanceof ArrayBuffer ? new Uint8Array(data) : (ArrayBuffer.isView(data) ? new Uint8Array(data.buffer, data.byteOffset, data.byteLength) : null))
        : null;
      if (u8 && u8.byteLength > 2621440) {
        var e = new Error("saveImageBuffer: image is too large (" + u8.byteLength + " bytes; limit 2621440).");
        e.code = "EFBIG";
        return Promise.reject(e);
      }
      var b64 = ""; try { b64 = bytesToBase64(data); } catch (_) { b64 = ""; }
      if (!b64) { return Promise.resolve(""); }
      return safeBridge("saveImageBuffer", [b64, String(ext || ""), name == null ? null : String(name)], function () { return ""; }, isStr);
    },
    savePastedText: function (text) { return safeBridge("savePastedText", [text == null ? "" : String(text)], function () { return ""; }, isStr); },
    trashPath: function (p) { return bridgeOkFlag("trashPath", [p == null ? "" : String(p)], true); },
    renamePath: function (p, name) { return bridgeMutation("renamePath", [p == null ? "" : String(p), name == null ? "" : String(name)], hasPath); },
    writeTextFile: writeTextFileGuarded,
    openSessionInTerminal: function (sid, opts) { var s = sid == null ? "" : String(sid); return safeBridge("openSessionInTerminal", opts === undefined ? [s] : [s, opts], function () { return { ok: false, error: "unsupported_in_native_embed" }; }, hasOk); },
    openPreviewInBrowser: function (url) { return bridgeOkFlag("openPreviewInBrowser", [String(url || "")], undefined); },
    setKeepAwake: function (mode) { bridgeCall("setKeepAwake", [mode]).catch(function () {}); },
    spellcheckDictionary: function (op, word) { return safeBridge("spellcheckDictionary", [op, word], function () { return false; }, isBool); },
    hostCapabilities: Object.freeze({ workerSidecar: "native" }),
    workerSidecar: {
      status: function (id) { return bridgeMutation("workerSidecar.status", [id == null ? "" : String(id)], hasEnabled, 30000); },
      enable: function (id, opts) { var cid = id == null ? "" : String(id); return bridgeMutation("workerSidecar.enable", opts === undefined ? [cid] : [cid, opts], hasEnabled, 660000); },
      disable: function (id) {
        return bridgeCall("workerSidecar.disable", [id == null ? "" : String(id)], 60000).then(function (r) {
          if (r && typeof r === "object" && typeof r.ok === "boolean" && Array.isArray(r.errors) && r.status && typeof r.status === "object") { return r; }
          if (isUnsupportedEmbed(r)) { throw unsupportedError("workerSidecar.disable"); }
          var e = new Error((r && (r.message || r.error)) ? String(r.message || r.error) : "workerSidecar.disable failed");
          if (r && r.error) { e.code = String(r.error); }
          throw e;
        });
      }
    },
    revealLogs: function () {
      var fail = function (p, e) { return { ok: false, path: p || "", error: e || "Native log reveal is unavailable in embedded mode" }; };
      return safeBridge("revealLogs", [], function () { return fail(); }, function (r) {
        return Boolean(r && typeof r === "object" && typeof r.ok === "boolean" && typeof r.path === "string");
      }).then(function (r) {
        if (r.ok || !r.path) { return r; }
        return sendReq("guest.dialog", { op: "revealPath", options: { path: r.path } }, 10000).then(
          function (d) { return (d === true || (d && d.ok === true)) ? { ok: true, path: r.path } : fail(r.path, (d && d.error) ? String(d.error) : r.error); },
          function () { return fail(r.path, r.error); }
        );
      });
    },
    openSessionWindow: function (sessionId, opts) {
      var sid = typeof sessionId === "string" ? sessionId.trim() : "";
      if (!sid) { return Promise.resolve({ ok: false, error: "invalid_session_id" }); }
      var o = (opts && typeof opts === "object") ? opts : {};
      return askWindow("openSessionWindow", [sid, {
        connectionId: o.connectionId != null ? o.connectionId : state.connectionId,
        profile: o.profile != null ? o.profile : state.profile
      }]);
    },
    openWindow: function (route) { return askWindow("openWindow", route && typeof route === "object" ? [route] : []); },
    continueBootstrapLocal: function () { return Promise.resolve({ ok: true }); },
    resetBootstrap: function () { return Promise.resolve({ ok: true }); },
    repairBootstrap: function () { return Promise.resolve({ ok: true }); },
    cancelBootstrap: function () { return Promise.resolve({ ok: true, cancelled: false }); },
    applyConnectionConfig: function (payload) {
      return bridgeMutation("applyConnectionConfig", [payload || {}], hasMode);
    },
    saveConnectionConfig: function (payload) {
      return bridgeMutation("saveConnectionConfig", [payload || {}], hasMode);
    },
    testConnectionConfig: function (payload) {
      var arg = payload || {};
      var baseUrl = (arg && arg.remoteUrl) ? String(arg.remoteUrl) : "";
      return bridgeCall("testConnectionConfig", [arg], arg.mode === "ssh" ? 100000 : 15000).then(
        function (r) { return normalizeTestResult(r, baseUrl); },
        function (err) {
          return { ok: false, reachable: false, baseUrl: baseUrl, error: errMessage(err, "connection_test_failed"), version: null };
        }
      );
    },
    probeConnectionConfig: function (remoteUrl) {
      var url = String(remoteUrl || "");
      var fail = function (msg) {
        return { authMode: "unknown", baseUrl: url, error: msg, providers: [], reachable: false, version: null };
      };
      return bridgeCall("probeConnectionConfig", [url], 15000).then(function (r) {
        if (!isUnsupportedEmbed(r) && r && typeof r === "object" && typeof r.reachable === "boolean") {
          var validAuth = r.authMode === "oauth" || r.authMode === "token" || r.authMode === "unknown";
          if (Array.isArray(r.providers) && validAuth) { return r; }
          var out = Object.assign({ authMode: "unknown", baseUrl: url, error: null, providers: [], version: null }, r);
          if (!validAuth) { out.authMode = "unknown"; }
          if (!Array.isArray(out.providers)) { out.providers = []; }
          return out;
        }
        return fail(isUnsupportedEmbed(r) ? "unsupported_in_native_embed" : ((r && (r.error || r.message)) ? String(r.error || r.message) : "probe_failed"));
      }, function (err) { return fail(errMessage(err, "probe_failed")); });
    },
    oauthLoginConnectionConfig: function (remoteUrl, opts) {
      var url = String(remoteUrl || "");
      var args = opts !== undefined ? [url, opts] : [url];
      var fail = function (msg) { return { ok: false, connected: false, baseUrl: url, error: msg }; };
      return bridgeCall("oauthLoginConnectionConfig", args, 0).then(function (r) {
        if (!isUnsupportedEmbed(r) && r && typeof r === "object" && typeof r.connected === "boolean") {
          return typeof r.ok === "boolean" ? r : Object.assign({ ok: Boolean(r.connected), baseUrl: url }, r);
        }
        var out = fail(isUnsupportedEmbed(r) ? "unsupported_in_native_embed" : ((r && (r.error || r.message)) ? String(r.error || r.message) : "oauth_login_failed"));
        if (r && typeof r.cancelled === "boolean") { out.cancelled = r.cancelled; }
        return out;
      }, function (err) { return fail(errMessage(err, "oauth_login_failed")); });
    },
    oauthLogoutConnectionConfig: function (remoteUrl) {
      return safeBridge("oauthLogoutConnectionConfig", [remoteUrl == null ? "" : String(remoteUrl)], function () {
        return { ok: false, connected: false };
      }, function (r) {
        return Boolean(r && typeof r === "object" && typeof r.ok === "boolean" && typeof r.connected === "boolean");
      });
    },
    sshResolveHost: function (host) {
      return safeBridge("sshResolveHost", [String(host || "")], function () {
        return { hostname: null, identityFile: null, port: null, user: null };
      }, function (r) { return Boolean(r && typeof r === "object" && "hostname" in r); });
    },
    sshConfigHosts: function () {
      return safeBridge("sshConfigHosts", [], function () { return { hosts: [] }; }, function (r) {
        return Boolean(r && typeof r === "object" && Array.isArray(r.hosts));
      });
    },
    mcpOauth: {
      listen: function () {
        return bridgeMutation("mcpOauth.listen", [], function (r) {
          return typeof r.id === "string" && typeof r.redirectUri === "string";
        });
      },
      wait: function (id, timeoutMs) {
        var args = timeoutMs === undefined ? [String(id || "")] : [String(id || ""), timeoutMs];
        var fail = function (e) { return { code: null, error: e, iss: null, state: null }; };
        return bridgeCall("mcpOauth.wait", args, 0).then(function (r) {
          if (!isUnsupportedEmbed(r) && r && typeof r === "object" && "code" in r && "state" in r && "error" in r) {
            return {
              code: typeof r.code === "string" ? r.code : null,
              error: typeof r.error === "string" ? r.error : null,
              iss: typeof r.iss === "string" ? r.iss : null,
              state: typeof r.state === "string" ? r.state : null
            };
          }
          return fail(isUnsupportedEmbed(r) ? "unsupported_in_native_embed" : "oauth_wait_failed");
        }, function (err) { return fail(errMessage(err, "oauth_wait_failed")); });
      },
      cancel: function (id) {
        return safeBridge("mcpOauth.cancel", [String(id || "")], function () { return false; }, function (r) {
          return typeof r === "boolean";
        });
      }
    },
    uiPreferences: uiPreferences,
    profile: {
      get: function () { return Promise.resolve({ profile: state.profile ? String(state.profile) : null }); },
      set: function (name) {
        return bridgeMutation("profile.set", [name == null ? null : String(name)], function (r) { return "profile" in r; }).then(function (r) {
          state.profile = r.profile || "default"; return r;
        });
      },
      remember: function (name) {
        var next = name == null ? null : String(name);
        return safeBridge("profile.remember", [next], function () {
          return { profile: state.profile || null };
        }, function (r) { return Boolean(r && typeof r === "object" && "profile" in r); });
      },
      getDefault: function () {
        return safeBridge("profile.getDefault", [], function () {
          return { connectionId: state.connectionId || null, profile: state.profile || "default" };
        }, function (r) { return r === null || Boolean(r && typeof r === "object" && typeof r.profile === "string"); });
      },
      setDefault: function (route) {
        var obj = (route && typeof route === "object")
          ? {
              connectionId: route.connectionId == null ? null : String(route.connectionId),
              profile: route.profile != null ? String(route.profile) : (state.profile || "default")
            }
          : {
              connectionId: state.connectionId || null,
              profile: route != null ? String(route) : (state.profile || "default")
            };
        return bridgeMutation("profile.setDefault", [obj], function (r) { return typeof r.profile === "string"; });
      },
      onDefaultChanged: function (cb) { return addListener(defaultProfileListeners, cb); }
    },
    openExternal: function (url) {
      return sendReq("guest.openExternal", { url: String(url || "") }, 10000).then(function () {});
    },
    readClipboard: function () {
      return sendReq("guest.clipboard", { op: "readText" }, 5000).then(
        function (r) {
          if (typeof r === "string") { return r; }
          return (r && r.ok === true && typeof r.text === "string") ? r.text : "";
        },
        function () { return ""; }
      );
    },
    writeClipboard: function (text) {
      return sendReq("guest.clipboard", { op: "writeText", text: text == null ? "" : String(text) }, 5000).then(
        function (r) { return Boolean(r === true || (r && r.ok === true)); },
        function () { return false; }
      );
    },
    saveClipboardImage: function () {
      return sendReq("guest.clipboard", { op: "saveImage" }, 10000).then(
        function (r) {
          if (typeof r === "string") { return r; }
          return (r && r.ok === true && typeof r.path === "string") ? r.path : "";
        },
        function () { return ""; }
      );
    },
    selectPaths: function (options) { return runSelectPaths(options); },
    selectSavePath: function (options) {
      return sendReq("guest.dialog", { op: "selectSavePath", options: options || {} }, 0).then(
        function (r) {
          if (typeof r === "string") { return r; }
          return (r && r.ok === true && !r.canceled && typeof r.path === "string") ? r.path : null;
        },
        function () { return null; }
      );
    },
    saveTextFileAs: function (options) {
      return sendReq("guest.dialog", { op: "saveTextFileAs", options: options || {} }, 0).then(
        function (r) {
          if (typeof r === "string") { return r ? { saved: true, path: r } : { saved: false, canceled: true }; }
          if (r && typeof r === "object") {
            if (typeof r.saved === "boolean") {
              var out = { saved: r.ok === false ? false : r.saved };
              if (typeof r.canceled === "boolean") { out.canceled = r.canceled; }
              if (typeof r.path === "string") { out.path = r.path; }
              if (typeof r.error === "string") { out.error = r.error; }
              return out;
            }
            if (r.ok === true && !r.canceled && typeof r.path === "string") { return { saved: true, path: r.path }; }
            if (typeof r.canceled === "boolean") { return { saved: false, canceled: r.canceled }; }
          }
          return { saved: false, canceled: true };
        },
        function () { return { saved: false, canceled: true }; }
      );
    },
    saveGatewayFile: function (options) {
      return sendReq("guest.dialog", { op: "saveGatewayFile", options: options || {} }, 0).then(
        function (r) { return (r && typeof r.saved === "boolean") ? r : { saved: false, canceled: true }; },
        function () { return { saved: false, canceled: true }; }
      );
    },
    saveImageFromUrl: function (url) {
      return sendReq("guest.dialog", { op: "saveImageFromUrl", options: { url: String(url || "") } }, 0).then(
        function (r) { return Boolean(r === true || (r && r.ok === true)); },
        function () { return false; }
      );
    },
    revealPath: function (p) {
      return sendReq("guest.dialog", { op: "revealPath", options: { path: p } }, 10000).then(
        function (r) { return Boolean(r === true || (r && r.ok === true)); },
        function () { return false; }
      );
    },
    openDir: function (p) {
      return sendReq("guest.dialog", { op: "openDir", options: { path: p } }, 10000).then(
        function (r) { return (r && typeof r.ok === "boolean") ? r : { ok: false, error: "unsupported" }; },
        function () { return { ok: false, error: "unsupported" }; }
      );
    },
    notify: function (payload) {
      return sendReq("guest.notify", (payload && typeof payload === "object") ? payload : {}, 5000).then(
        function (r) { return Boolean(r === true || (r && r.ok === true)); },
        function () { return false; }
      );
    },
    notifySupported: function () { return Promise.resolve(true); },
    setNativeTheme: function (mode) {
      sendEvt("guest.themeReported", {
        mode: mode || state.theme.mode || "dark",
        renderedMode: state.theme.resolvedMode || "dark",
        chromeBg: state.theme.chromeBg || ""
      });
    },
    setTitleBarTheme: function (theme) {
      var bg = (theme && typeof theme.background === "string")
        ? theme.background
        : ((theme && theme.chromeBg) ? String(theme.chromeBg) : (state.theme.chromeBg || ""));
      sendEvt("guest.themeReported", {
        mode: state.theme.mode || "dark",
        renderedMode: state.theme.resolvedMode || "dark",
        chromeBg: bg
      });
    },
    setActiveWork: function (payload) {
      var n = (payload && typeof payload === "object") ? Number(payload.count || 0) : 0;
      activeWorkCount = (isFinite(n) && n > 0) ? n : 0;
      syncDirtyState();
    },
    settings: {
      getDefaultProjectDir: function () {
        return safeBridge("settings.getDefaultProjectDir", [], function () {
          return { defaultLabel: "", dir: null, resolvedCwd: "" };
        }, function (r) {
          return Boolean(r && typeof r === "object" && typeof r.resolvedCwd === "string");
        });
      },
      setDefaultProjectDir: function (dir) {
        var d = dir == null ? null : String(dir);
        return bridgeMutation("settings.setDefaultProjectDir", [d], function (r) { return "dir" in r; });
      },
      pickDefaultProjectDir: function () {
        var cancel = function () { return { canceled: true, dir: null }; };
        return bridgeCall("settings.pickDefaultProjectDir", [], 0).then(function (r) {
          if (!isUnsupportedEmbed(r)) {
            return (r && typeof r === "object" && typeof r.canceled === "boolean") ? r : cancel();
          }
          return runSelectPaths({ directories: true, files: false, multiple: false }).then(function (list) {
            return list.length > 0 ? { canceled: false, dir: list[0] } : cancel();
          }, cancel);
        }, cancel);
      }
    },
    readFileDataUrl: function (p) {
      var s = typeof p === "string" ? p : "", fail = function (c, m) { return { ok: false, error: c || "unsupported", message: m || "Unavailable in embedded mode", path: s }; };
      return bridgeCall("readFileDataUrl", [p]).then(function (r) {
        if (typeof r === "string") { return r; }
        if (!isUnsupportedEmbed(r) && !(r && r.ok === false && r.error === "unsupported")) { return (r && r.ok === false) ? r : fail(); }
        if (!s || s.indexOf("\0") !== -1) { return fail(); }
        var q; try { q = "path=" + encodeURIComponent(s) + (state.profile ? "&profile=" + encodeURIComponent(String(state.profile)) : ""); } catch (_) { return fail(); }
        return sendReq("guest.api", { request: { method: "GET", path: "/api/fs/read-data-url?" + q, profile: state.profile } }, 60000).then(function (res) {
          var u = typeof res === "string" ? res : (res && typeof res.dataUrl === "string" ? res.dataUrl : "");
          return !/^data:/i.test(u) ? fail() : (dataUrlTooLarge(u) ? fail("too-large", "File exceeds the attachment size limit") : u);
        }, function (e) { return fail(e && e.code ? String(e.code) : "unsupported", errMessage(e, "Unavailable in embedded mode")); });
      }, function () { return fail(); });
    },
    connections: {
      list: function () { return bridgeCall("connections.list", []).then(connectionsRegistry); },
      save: function (payload) { return bridgeMutation("connections.save", [payload || {}], hasRegistry); },
      remove: function (id) { return bridgeMutation("connections.remove", [id == null ? "" : String(id)], hasRegistry); },
      setPrimary: function (id) { return bridgeMutation("connections.setPrimary", [id == null ? "" : String(id)], hasRegistry); },
      setLaunchMode: function (mode) { return bridgeMutation("connections.setLaunchMode", [String(mode)], hasRegistry); },
      setLastUsed: function (id) { return bridgeMutation("connections.setLastUsed", [id == null ? "" : String(id)], hasRegistry); },
      test: function (id) {
        return bridgeCall("connections.test", [id == null ? "" : String(id)], 100000).then(
          function (r) { return normalizeTestResult(r); },
          function (err) { return { ok: false, reachable: false, error: errMessage(err, "connection_test_failed") }; }
        );
      },
      onChanged: function (cb) { return addListener(connListeners, cb); }
    },
    terminal: {
      attach: function () { return Promise.resolve(false); },
      cwd: function () { return Promise.resolve(null); },
      dispose: function () { return Promise.resolve(false); },
      onData: noopSub,
      onExit: noopSub,
      resize: function () { return Promise.resolve(false); },
      start: function () {
        return Promise.resolve({ id: "", cwd: "", shell: "", unavailable: "no-shell" });
      },
      write: function () { return Promise.resolve(false); }
    },
    logLine: function (line) {
      bridgeCall("logLine", [line == null ? "" : String(line)]).catch(function () {});
    },
    reportRendererError: function (err) {
      bridgeCall("reportRendererError", [err]).catch(function () {});
    },
    getRecentLogs: function (limit) {
      return safeBridge("getRecentLogs", limit === undefined ? [] : [limit], function () { return { path: "", lines: [] }; },
        function (r) { return Boolean(r && typeof r === "object" && typeof r.path === "string" && Array.isArray(r.lines)); });
    },
    updateHold: {
      quit: function () { return Promise.resolve({ ok: false }); },
      recheck: function () { return Promise.resolve({ ok: false }); },
      startAnyway: function () { return Promise.resolve({ ok: false }); }
    },
    themes: {
      searchMarketplace: function (query) {
        var q = query == null ? "" : String(query);
        return safeBridge("themes.searchMarketplace", [q], function () { return []; }, Array.isArray, 25000);
      },
      fetchMarketplace: function (id) {
        var s = id == null ? "" : String(id);
        var empty = function () { return { extensionId: s, displayName: s, themes: [] }; };
        return bridgeCall("themes.fetchMarketplace", [s], 45000).then(function (r) {
          if (isUnsupportedEmbed(r)) { return empty(); }
          if (r && typeof r === "object" && r.ok === false) {
            var err = new Error(String(r.message || r.error || "themes.fetchMarketplace failed"));
            if (r.error) { err.code = String(r.error); }
            throw err;
          }
          return (r && typeof r.extensionId === "string" && typeof r.displayName === "string" && Array.isArray(r.themes)) ? r : empty();
        }, function (err) {
          if (err && err.code === "timeout") { throw err; }
          return empty();
        });
      }
    },
    zoom: {
      factor: function () { return zoomPercent / 100; },
      get: function () { return Promise.resolve({ level: zoomLevel, percent: zoomPercent }); },
      setPercent: function (percent) {
        var p = Number(percent);
        if (isFinite(p) && p > 0) {
          zoomPercent = Math.max(1, Math.round(p));
          zoomLevel = Math.log(zoomPercent / 100) / Math.log(1.2);
          emitListeners(zoomListeners, { level: zoomLevel, percent: zoomPercent });
          bridgeCall("zoom.setPercent", [p]).catch(function () {});
        }
      },
      onChanged: function (cb) { return addListener(zoomListeners, cb); }
    },
    getBootstrapState: function () { return Promise.resolve(readyBootstrapState()); },
    getBootProgress: function () { return Promise.resolve(readyBootProgress()); },
    onBootProgress: noopSub,
    onBootstrapEvent: noopSub
  }, buildFindBridge(), buildSettingsBridge(), buildPluginBridge());
}
"###;

#[cfg(test)]
#[path = "script_stubs_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "script_stubs_ext_tests.rs"]
mod ext_tests;
