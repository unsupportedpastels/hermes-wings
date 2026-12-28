//! Desktop features the page asks the computer for: machine facts, site icons, restart, and the
//! saved keep-awake and F12 choices. An entry exists only where it has a native effect, because the
//! page hides the control of a missing one.

/// JavaScript spliced into the document-start script; helpers belong to `script.rs` and
/// `script_stubs.rs`.
pub(super) const NATIVE_JS: &str = r###"var nativeListeners = Object.create(null);
function onNative(name) {
  return function (cb) {
    if (!nativeListeners[name]) { nativeListeners[name] = []; }
    return addListener(nativeListeners[name], cb);
  };
}

function nativeDesktop(desktop) {
  var platform = String(B.platform || "linux");
  desktop.onAgentRosterChanged = onNative("agentRoster");
  desktop.onKeepAwakeOffer = onNative("keepAwakeOffer");
  desktop.getMachineProfile = function () {
    return bridgeMutation("getMachineProfile", [], function (r) { return typeof r.platform === "string"; });
  };
  desktop.resolveFavicon = function (url) {
    return bridgeCall("resolveFavicon", [String(url || "")], 60000).then(function (r) {
      return r && typeof r.icon === "string" ? r.icon : "";
    }, function () { return ""; });
  };
  desktop.relaunchApp = function () { return bridgeMutation("relaunchApp", []).then(function () {}); };
  var statusOf = function (r) { return r.status; };
  var hasStatus = function (r) { return Boolean(r.status && typeof r.status === "object"); };
  if (platform === "win32" || platform === "darwin") {
    desktop.minimizeToTray = {
      get: function () { return bridgeMutation("minimizeToTray.get", [], hasStatus).then(statusOf); },
      set: function (on) { return bridgeMutation("minimizeToTray.set", [on === true], hasStatus).then(statusOf); },
      onChanged: onNative("minimizeToTray")
    };
    // Settings only: the window itself is native.
    desktop.quickEntry = {
      getSettings: function () { return bridgeMutation("quickEntry.getSettings", [], hasStatus).then(statusOf); },
      setSettings: function (patch) { return bridgeMutation("quickEntry.setSettings", [patch || {}], hasStatus).then(statusOf); }
    };
  }
  desktop.gatewayService = {
    get: function () { return bridgeMutation("gatewayService.get", [], hasStatus, 30000).then(statusOf); },
    set: function (on) {
      return bridgeMutation("gatewayService.set", [on === true], hasStatus, 150000).then(statusOf);
    },
    onChanged: onNative("gatewayService")
  };
  desktop.transferSource = function (profile) {
    return bridgeMutation("transferSource", [profile == null ? null : String(profile)], function (r) {
      return typeof r.identity === "string";
    }).then(function (r) { return r.identity; });
  };
  var api = desktop.api;
  desktop.api = function (request) {
    var expected = request && request.expectedTransferSource;
    if (expected === undefined) { return api(request); }
    return desktop.transferSource(request.profile).then(function (current) {
      if (current !== expected) {
        throw Object.assign(new Error("Transfer source changed"), { hermesIpc: "transfer-target-changed" });
      }
      return api(request);
    });
  };
  if (platform === "win32") {
    desktop.setDisableF12 = function (on) { bridgeCall("setDisableF12", [on === true]).catch(function () {}); };
  }
  // The page starts with empty storage and reports its own defaults, which would replace what the
  // person chose earlier. Give it the native choice first.
  var saved = (B.uiPreferencesSnapshot && B.uiPreferencesSnapshot.values) || {};
  ["hermes.desktop.keepAwakeMode.v1", "hermes.desktop.disableF12.v1"].forEach(function (key) {
    if (typeof saved[key] === "string") { syncEmbedLsKey(key, saved[key], false); }
  });
  return desktop;
}"###;

#[cfg(test)]
#[path = "script_native_tests.rs"]
mod tests;
