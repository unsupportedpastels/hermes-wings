//! P1-A, P1-B, and P2 desktop plugin bootstrap helpers and
//! `window.hermesDesktop` bridge methods interpolated by [`super::script`].

pub(super) const PLUGIN_BOOTSTRAP_JS: &str = r###"var previewFileListeners = [];
var pluginFilesListeners = [];
var deepLinkListeners = [];
var pluginInvokeListeners = [];
var openWorkspaceListeners = [];
var revealPaneListeners = [];
function defineWingsHook(name, fn) {
  Object.defineProperty(window, name, {
    value: fn,
    configurable: true,
    writable: false,
    enumerable: false
  });
}
function handlePluginHostEvent(type, p) {
  switch (type) {
    case "host.previewFileChanged": emitListeners(previewFileListeners, p); break;
    case "host.pluginFilesChanged": emitListeners(pluginFilesListeners, p); break;
    case "host.deepLink": emitListeners(deepLinkListeners, p); break;
    case "host.pluginInvoke": emitListeners(pluginInvokeListeners, p); break;
    case "host.openWorkspace": emitListeners(openWorkspaceListeners, p); break;
    case "host.revealPane": emitListeners(revealPaneListeners, p); break;
    default: break;
  }
}
function pickWorkspaceOptions(raw) {
  var out = {};
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) { return out; }
  var hasOwn = Object.prototype.hasOwnProperty;
  var strKeys = ["title", "surface", "profile", "connectionId", "route"];
  for (var i = 0; i < strKeys.length; i += 1) {
    var k = strKeys[i];
    if (hasOwn.call(raw, k) && typeof raw[k] === "string") { out[k] = raw[k]; }
  }
  if (hasOwn.call(raw, "start") && typeof raw.start === "boolean") { out.start = raw.start; }
  return out;
}
var CHROME_MAX_ITEMS = 32;
var CHROME_MAX_SCAN = 256;
var CHROME_MAX_STR = 128;
var CHROME_MAX_TOOLTIP = 200;
function ownProp(obj, key) {
  return Object.prototype.hasOwnProperty.call(obj, key) ? obj[key] : undefined;
}
function pickChromeId(raw) {
  if (typeof raw !== "string" || !/^[A-Za-z0-9_.-]{1,128}$/.test(raw)) { return null; }
  return (raw === "." || raw.indexOf("..") !== -1) ? null : raw;
}
function pickChromeText(raw, maxLen) {
  if (typeof raw !== "string") { return null; }
  var s = raw.replace(/[\u0000-\u001f\u007f-\u009f]/g, "").trim();
  if (!s) { return null; }
  if (s.length > maxLen) { s = Array.from(s).slice(0, maxLen).join("").trim(); }
  return s || null;
}
function pickChromeIcon(raw) {
  if (typeof raw !== "string") { return null; }
  var s = raw.trim();
  return /^[A-Za-z0-9_-]{1,128}$/.test(s) ? s : null;
}
function pickChromeRoute(raw) {
  if (typeof raw !== "string" || /[\u0000-\u001f\u007f-\u009f]/.test(raw)) { return null; }
  var s = raw.replace(/^ +| +$/g, "");
  if (!s || s.length > CHROME_MAX_STR || s.charAt(0) !== "/") { return null; }
  if (s.indexOf("..") !== -1 || s.indexOf("//") !== -1 || /[\\#\s]/.test(s)) { return null; }
  if (/(?:%2e%2e|%2e\.|\.%2e|%2f|%5c|%00|%0d|%0a|%25)/.test(s.toLowerCase())) { return null; }
  return s;
}
function pickChromeOrder(raw) {
  if (typeof raw !== "number" || !isFinite(raw)) { return null; }
  var n = raw < 0 ? Math.ceil(raw) : Math.floor(raw);
  if (n < -2147483648) { return -2147483648; }
  if (n > 2147483647) { return 2147483647; }
  return n === 0 ? 0 : n;
}
function pickChromeSide(raw) {
  if (typeof raw !== "string") { return null; }
  var s = raw.trim().toLowerCase();
  return (s === "left" || s === "right") ? s : null;
}
function pickChromeList(raw, mapItem) {
  var out = [];
  if (!Array.isArray(raw)) { return out; }
  var seen = Object.create(null);
  var limit = raw.length < CHROME_MAX_SCAN ? raw.length : CHROME_MAX_SCAN;
  for (var i = 0; i < limit && out.length < CHROME_MAX_ITEMS; i += 1) {
    var src = raw[i];
    if (!src || typeof src !== "object" || Array.isArray(src)) { continue; }
    var id = pickChromeId(ownProp(src, "id"));
    var pluginId = pickChromeId(ownProp(src, "pluginId"));
    if (!id || !pluginId) { continue; }
    var key = pluginId + "\u0000" + id;
    if (seen[key]) { continue; }
    var item = mapItem(src, { id: id, pluginId: pluginId });
    if (!item) { continue; }
    seen[key] = true;
    out.push(item);
  }
  return out;
}
function sanitizePluginChromeSnapshot(snapshot) {
  return {
    navItems: pickChromeList(ownProp(snapshot, "navItems"), function (src, out) {
      var label = pickChromeText(ownProp(src, "label"), CHROME_MAX_STR);
      var route = pickChromeRoute(ownProp(src, "route"));
      if (!label || !route) { return null; }
      out.label = label;
      out.route = route;
      var icon = pickChromeIcon(ownProp(src, "icon"));
      var badge = pickChromeText(ownProp(src, "badge"), CHROME_MAX_STR);
      var order = pickChromeOrder(ownProp(src, "order"));
      if (icon) { out.icon = icon; }
      if (badge) { out.badge = badge; }
      if (order !== null) { out.order = order; }
      return out;
    }),
    titlebarTools: pickChromeList(ownProp(snapshot, "titlebarTools"), function (src, out) {
      var label = pickChromeText(ownProp(src, "label"), CHROME_MAX_STR);
      if (!label) { return null; }
      out.label = label;
      var tooltip = pickChromeText(ownProp(src, "tooltip"), CHROME_MAX_TOOLTIP);
      var icon = pickChromeIcon(ownProp(src, "icon"));
      var order = pickChromeOrder(ownProp(src, "order"));
      var active = ownProp(src, "active");
      if (tooltip) { out.tooltip = tooltip; }
      if (icon) { out.icon = icon; }
      if (order !== null) { out.order = order; }
      if (typeof active === "boolean") { out.active = active; }
      return out;
    }),
    statusItems: pickChromeList(ownProp(snapshot, "statusItems"), function (src, out) {
      var text = pickChromeText(ownProp(src, "text"), CHROME_MAX_STR);
      if (!text) { return null; }
      out.text = text;
      var side = pickChromeSide(ownProp(src, "side"));
      var tooltip = pickChromeText(ownProp(src, "tooltip"), CHROME_MAX_TOOLTIP);
      var icon = pickChromeIcon(ownProp(src, "icon"));
      var order = pickChromeOrder(ownProp(src, "order"));
      var clickable = ownProp(src, "clickable");
      if (side) { out.side = side; }
      if (tooltip) { out.tooltip = tooltip; }
      if (icon) { out.icon = icon; }
      if (order !== null) { out.order = order; }
      if (typeof clickable === "boolean") { out.clickable = clickable; }
      return out;
    })
  };
}
defineWingsHook("__wingsReportPluginChrome", function (snapshot) {
  if (!snapshot || typeof snapshot !== "object" || Array.isArray(snapshot)) { return false; }
  return postRaw({
    v: B.bridgeVersion,
    kind: "evt",
    type: "guest.pluginChromeSnapshot",
    payload: sanitizePluginChromeSnapshot(snapshot)
  });
});
defineWingsHook("__wingsOnPluginInvoke", function (cb) { return addListener(pluginInvokeListeners, cb); });
defineWingsHook("__wingsOnOpenWorkspace", function (cb) { return addListener(openWorkspaceListeners, cb); });
defineWingsHook("__wingsOnRevealPane", function (cb) { return addListener(revealPaneListeners, cb); });
defineWingsHook("__wingsOpenWorkspace", function (workspaceId, options) {
  if (typeof workspaceId !== "string" || !workspaceId) {
    return Promise.resolve({ ok: false, error: "invalid_workspace_id" });
  }
  return safeBridge("host.openWorkspace", [workspaceId, pickWorkspaceOptions(options)], function () {
    return { ok: false, error: "unsupported" };
  }, function (r) {
    return Boolean(r && typeof r === "object" && typeof r.ok === "boolean");
  });
});
defineWingsHook("__wingsRevealPane", function (paneId) {
  if (typeof paneId !== "string" || !paneId) {
    return Promise.resolve({ ok: false, error: "invalid_pane_id" });
  }
  return safeBridge("host.revealPane", [paneId], function () {
    return { ok: false, error: "unsupported" };
  }, function (r) {
    return Boolean(r && typeof r === "object" && typeof r.ok === "boolean");
  });
});
var PLUGIN_DECISIONS_KEY = "hermes.desktop.pluginDecisions.v2";
var NATIVE_NOTIFY_KEY = "hermes:native-notifications";
var syncingDecisions = false;
var syncingNativeNotify = false;
var origStorageSetItem = null;

function normalizeDecisionMap(raw) {
  var src = (raw && typeof raw === "object" && !Array.isArray(raw))
    ? (raw.values && typeof raw.values === "object" && !Array.isArray(raw.values) ? raw.values : raw)
    : null;
  if (!src) { return null; }
  var out = {};
  var keys = Object.keys(src);
  for (var i = 0; i < keys.length; i += 1) {
    var k = keys[i];
    if (!isUnsafeKey(k) && typeof src[k] === "boolean") { out[k] = src[k]; }
  }
  return out;
}

function hydratePluginDecisions(raw) {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) { return; }
  if (typeof raw.exists === "boolean" && !raw.exists) { return; }
  var map = normalizeDecisionMap(raw);
  if (!map) { return; }
  syncingDecisions = true;
  try {
    var ls = typeof window.localStorage !== "undefined" && window.localStorage;
    if (ls) {
      var serialized = JSON.stringify(map);
      if (origStorageSetItem) { origStorageSetItem.call(ls, PLUGIN_DECISIONS_KEY, serialized); }
      else if (typeof ls.setItem === "function") { ls.setItem(PLUGIN_DECISIONS_KEY, serialized); }
    }
  } catch (_) {} finally {
    syncingDecisions = false;
  }
}

// Settings Desktop keeps in page storage only; native pickers and the empty chat follow them too.
var PAGE_ONLY_KEYS = ["hermes.desktop.model-pricing.v1", "hermes.desktop.intro-splash.v1"];

function hydrateNativeNotify(raw) {
  var src = (raw && typeof raw === "object" && !Array.isArray(raw))
    ? (raw.values && typeof raw.values === "object" && !Array.isArray(raw.values) ? raw.values : raw)
    : null;
  if (!src) { return; }
  hydrateStorageKey(NATIVE_NOTIFY_KEY, ownProp(src, NATIVE_NOTIFY_KEY));
  for (var i = 0; i < PAGE_ONLY_KEYS.length; i += 1) {
    hydrateStorageKey(PAGE_ONLY_KEYS[i], ownProp(src, PAGE_ONLY_KEYS[i]));
  }
}

function hydrateStorageKey(key, rawVal) {
  var val = typeof rawVal === "string"
    ? rawVal
    : (rawVal && typeof rawVal === "object" && !Array.isArray(rawVal) ? JSON.stringify(rawVal) : null);
  if (!val) { return; }
  syncingNativeNotify = true;
  try {
    var ls = typeof window.localStorage !== "undefined" && window.localStorage;
    if (ls) {
      if (typeof ls.getItem === "function" && ls.getItem(key) === val) { return; }
      if (origStorageSetItem) { origStorageSetItem.call(ls, key, val); }
      else if (typeof ls.setItem === "function") { ls.setItem(key, val); }
    }
  } catch (_) {} finally {
    syncingNativeNotify = false;
  }
}

(function installPluginDecisionsMirror() {
  try {
    var ls = typeof window.localStorage !== "undefined" && window.localStorage;
    if (!ls) { return; }
    var proto = (typeof Storage === "function" && Storage.prototype) ? Storage.prototype : null;
    var wrapMethod = function (name, onChange) {
      var fn = typeof ls[name] === "function"
        ? ls[name]
        : (proto && typeof proto[name] === "function" ? proto[name] : null);
      if (!fn) { return null; }
      var wrapped = function (k, v) {
        var res = fn.apply(this, arguments);
        if (this === ls) {
          if (k === PLUGIN_DECISIONS_KEY && !syncingDecisions) { onChange(PLUGIN_DECISIONS_KEY, v); }
          else if ((k === NATIVE_NOTIFY_KEY || PAGE_ONLY_KEYS.indexOf(k) !== -1) && !syncingNativeNotify) { onChange(k, v); }
        }
        return res;
      };
      try { ls[name] = wrapped; } catch (_) {}
      if (ls[name] !== wrapped && proto) {
        try {
          Object.defineProperty(proto, name, { value: wrapped, configurable: true, writable: true });
        } catch (_) {}
      }
      return fn;
    };
    origStorageSetItem = wrapMethod("setItem", function (k, v) {
      if (k === PLUGIN_DECISIONS_KEY) {
        bridgeCall("pluginDecisions.write", [String(v)]).catch(function () {});
        return;
      }
      var raw = String(v);
      // The page stores its settings again on every load; only a change is worth a message.
      if (k !== NATIVE_NOTIFY_KEY && snapshot && snapshot.values && ownProp(snapshot.values, k) === raw) { return; }
      if (snapshot && snapshot.values) { snapshot.values[k] = raw; }
      var vals = {};
      vals[k] = raw;
      bridgeCall("uiPreferences.write", [{ values: vals }]).catch(function () {});
    });
    wrapMethod("removeItem", function (k) {
      if (k === PLUGIN_DECISIONS_KEY) {
        bridgeCall("pluginDecisions.write", ["{}"]).catch(function () {});
        return;
      }
      if (snapshot && snapshot.values) { delete snapshot.values[k]; }
      var vals = {};
      vals[k] = null;
      bridgeCall("uiPreferences.write", [{ values: vals }]).catch(function () {});
    });
  } catch (_) {}
})();

if (B.pluginDecisions) { hydratePluginDecisions(B.pluginDecisions); }
if (snapshot && snapshot.values) { hydrateNativeNotify(snapshot); }
addListener(uiPrefListeners, hydrateNativeNotify);

function readPluginSourceImpl(filePath) {
  var s = typeof filePath === "string" ? filePath : "";
  var fail = function (c, m, p) {
    return { ok: false, error: c || "unsupported", message: m || "Unavailable in embedded mode", path: p != null ? p : s };
  };
  return bridgeCall("readPluginSourceTicket", [filePath], 30000).then(function (res) {
    var outPath = (res && typeof res.path === "string") ? res.path : s;
    if (res && typeof res.text === "string") { return { byteSize: res.text.length, path: outPath, text: res.text, truncated: false }; }
    if (!res || typeof res !== "object" || res.ok === false || typeof res.ticket !== "string" || !res.ticket) {
      return fail(res && res.error ? String(res.error) : "unsupported", res && res.message ? String(res.message) : undefined, outPath);
    }
    if (typeof fetch !== "function") { return fail("unsupported", "fetch unavailable", outPath); }
    var hdrs = { "x-wings-plugin-ticket": res.ticket };
    if (typeof res.scope === "string" && res.scope) { hdrs["x-wings-window-scope"] = res.scope; }
    return fetch("/__wings_plugin_source", { headers: hdrs, cache: "no-store" }).then(function (r) {
      if (!r || !r.ok) { return fail(r && r.status === 413 ? "EFBIG" : ("http_" + (r ? r.status : 0)), "Failed to read plugin source", outPath); }
      return r.text().then(function (text) {
        return { byteSize: typeof res.byteSize === "number" ? res.byteSize : text.length, path: outPath, text: text, truncated: false };
      });
    }, function (e) { return fail("fetch_failed", errMessage(e, "Failed to read plugin source"), outPath); });
  }, function (e) { return fail(e && e.code ? String(e.code) : "unsupported", errMessage(e, "Unavailable in embedded mode"), s); });
}"###;

pub(super) const PLUGIN_STUBS_JS: &str = r###"function buildPluginBridge() {
  return {
    desktopPluginsRoot: function () {
      return safeBridge("desktopPluginsRoot", [], function () { return ""; }, function (r) { return typeof r === "string"; });
    },
    readDir: function (p) {
      return safeBridge("readDir", [p], function () {
        return { entries: [], error: "unsupported_in_native_embed" };
      }, function (r) { return Boolean(r && typeof r === "object" && Array.isArray(r.entries)); });
    },
    readFileText: function (p, opts) {
      return safeBridge("readFileText", opts === undefined ? [p] : [p, opts], function () {
        return { ok: false, error: "unsupported", message: "Unavailable in embedded mode", path: String(p || "") };
      }, function (r) {
        return Boolean(r && typeof r === "object" && (typeof r.text === "string" || r.ok === false));
      });
    },
    readPluginSource: readPluginSourceImpl,
    reconcileDesktopPlugins: function () {
      return safeBridge("reconcileDesktopPlugins", [], function () { return []; }, Array.isArray);
    },
    reconcileDesktopPluginsReport: function () {
      return safeBridge("reconcileDesktopPluginsReport", [], function () {
        return { published: [], refused: [] };
      }, function (r) { return Boolean(r && typeof r === "object" && Array.isArray(r.published)); });
    },
    adoptDesktopHalf: function (payload) {
      return safeBridge("adoptDesktopHalf", [payload], function () {
        return { published: [], refused: [] };
      }, function (r) {
        return Boolean(r && typeof r === "object" && (Array.isArray(r.published) || r.ok === false));
      });
    },
    removeDesktopPlugin: function (payload) {
      return safeBridge("removeDesktopPlugin", [payload], function () {
        return { ok: false, error: "unsupported_in_native_embed" };
      }, function (r) { return Boolean(r && typeof r === "object" && typeof r.ok === "boolean"); });
    },
    watchDirectory: function (dir) {
      var path = dir == null ? "" : String(dir);
      return safeBridge("watchDirectory", [dir], function () {
        return { ok: false, error: "unsupported", path: path };
      }, function (r) {
        return Boolean(r && typeof r === "object" && ((typeof r.id === "string" && typeof r.path === "string") || r.ok === false));
      });
    },
    watchPreviewFile: function (url, opts) {
      var path = url ? String(url) : "";
      var args = opts === undefined ? [url] : [url, opts];
      return safeBridge("watchPreviewFile", args, function () {
        return { ok: false, error: "unsupported", message: "Preview file watch is unavailable in embedded mode", path: path };
      }, function (r) {
        return Boolean(r && typeof r === "object" && (typeof r.id === "string" || r.ok === false));
      });
    },
    stopPreviewFileWatch: function (id) {
      return safeBridge("stopPreviewFileWatch", [id], function () { return false; }, function (r) {
        return typeof r === "boolean";
      });
    },
    onPreviewFileChanged: function (cb) { return addListener(previewFileListeners, cb); },
    probePluginRepo: function (payload) {
      var arg = (payload && typeof payload === "object") ? payload : {};
      var fail = function (e) {
        return { ok: false, agent: false, desktop: false, warnings: [], unavailable: true, error: e || "unsupported_in_native_embed" };
      };
      return bridgeCall("probePluginRepo", [arg], 120000).then(function (r) {
        if (!r || typeof r !== "object" || typeof r.ok !== "boolean") { return fail(); }
        if (typeof r.agent === "boolean" && typeof r.desktop === "boolean") { return r; }
        return Object.assign(fail(r.error ? String(r.error) : undefined), r, { agent: Boolean(r.agent), desktop: Boolean(r.desktop) });
      }, function (e) { return fail(errMessage(e, "probe_failed")); });
    },
    installDesktopPlugin: function (payload) {
      var arg = (payload && typeof payload === "object") ? payload : {};
      return safeBridge("installDesktopPlugin", [arg], function () {
        return { ok: false, error: "unsupported_in_native_embed" };
      }, function (r) {
        return Boolean(r && typeof r === "object" && typeof r.ok === "boolean");
      }, 120000);
    },
    pluginFiles: {
      request: function (pluginId, labels) {
        var args = labels === undefined ? [pluginId] : [pluginId, labels];
        return safeBridge("pluginFiles.request", args, function () {
          return { ok: false, error: "unavailable", message: "Plugin file access is unavailable in embedded mode." };
        }, function (r) {
          return Boolean(r && typeof r === "object" && typeof r.ok === "boolean");
        }, 0);
      },
      grants: function (pluginId) {
        return safeBridge("pluginFiles.grants", [pluginId], function () { return []; }, Array.isArray);
      },
      revoke: function (pluginId, folderId) {
        var args = folderId === undefined ? [pluginId] : [pluginId, folderId];
        return bridgeMutation("pluginFiles.revoke", args, function (r) {
          return r.ok === true && typeof r.removed === "number";
        });
      },
      op: function (pluginId, request) {
        return safeBridge("pluginFiles.op", [pluginId, request], function () {
          return { ok: false, error: "unavailable", message: "Plugin file access is unavailable in embedded mode." };
        }, function (r) {
          return Boolean(r && typeof r === "object" && typeof r.ok === "boolean");
        });
      },
      onChanged: function (cb) { return addListener(pluginFilesListeners, cb); }
    },
    onDeepLink: function (cb) { return addListener(deepLinkListeners, cb); },
    signalDeepLinkReady: function () {
      return safeBridge("signalDeepLinkReady", [], function () { return { ok: false }; }, function (r) {
        return Boolean(r && typeof r === "object" && typeof r.ok === "boolean");
      });
    }
  };
}"###;

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::process::{Command, Stdio};

    use serde_json::json;

    use crate::bridge::{
        PortalBridgeFromWeb, PortalBridgeToWeb, WorkspaceOpenSpec, encode_host_message_script,
    };
    use crate::embed::{PortalEmbedConfig, RecordingUpstream, build_at_document_start_script};
    use crate::{BrowserHost, RecordingWebView, SecondarySurface, WebViewConfig, WebViewHost};

    #[test]
    fn workspace_bridge_variants_round_trip_and_standalone_host_replies_unsupported() {
        let spec = WorkspaceOpenSpec {
            workspace_id: "hermes-bots:screen:ops".into(),
            title: Some("Ops".into()),
            surface: Some("tool-panel".into()),
            profile: Some("ops".into()),
            connection_id: Some("local".into()),
            route: Some("/profiles?profile=ops&connectionId=local&screen=open".into()),
            start: Some(false),
        };
        let to_msgs = [
            PortalBridgeToWeb::OpenWorkspace(spec.clone()),
            PortalBridgeToWeb::RevealPane {
                pane_id: "plugin-workspace:hermes-bots:screen:ops".into(),
            },
        ];
        for m in to_msgs {
            let wire = serde_json::to_string(&m).unwrap();
            assert_eq!(serde_json::from_str::<PortalBridgeToWeb>(&wire).unwrap(), m);
        }
        let from_msgs = [
            PortalBridgeFromWeb::OpenWorkspace {
                id: "w-1".into(),
                spec,
            },
            PortalBridgeFromWeb::RevealPane {
                id: "w-2".into(),
                pane_id: "plugin-workspace:hermes-bots:screen:ops".into(),
            },
            PortalBridgeFromWeb::PluginChromeSnapshot {
                nav_items: vec![
                    json!({ "id": "n1", "pluginId": "kanban", "label": "Board", "route": "/kanban" }),
                ],
                titlebar_tools: vec![json!({ "id": "t1", "pluginId": "radio", "label": "Radio" })],
                status_items: vec![json!({ "id": "s1", "pluginId": "radio", "text": "Idle" })],
            },
        ];
        for m in from_msgs {
            let wire = serde_json::to_string(&m).unwrap();
            assert_eq!(
                serde_json::from_str::<PortalBridgeFromWeb>(&wire).unwrap(),
                m
            );
        }
        let bh = BrowserHost::recording(Default::default(), Default::default(), None);
        let rec = RecordingWebView::new(&WebViewConfig::default(), bh);
        let mut host = WebViewHost::new();
        host.ensure_surface_with(SecondarySurface::Plugins, || {
            Ok((Box::new(rec.clone()), None))
        })
        .unwrap();
        host.mark_ready();
        let up = RecordingUpstream::default();
        for method in ["host.openWorkspace", "host.revealPane"] {
            let payload = json!({
                "type": "guest.bridge",
                "payload": { "id": method, "method": method, "args": ["x"] }
            })
            .to_string();
            assert!(host.dispatch_bridge_message(&payload, &up).is_some());
        }
        let calls = rec.calls().join("\n");
        assert!(calls.contains("\"unsupported\":true"), "{calls}");
        let snap_payload = json!({
            "v": 1,
            "kind": "evt",
            "type": "guest.pluginChromeSnapshot",
            "payload": {}
        })
        .to_string();
        assert_eq!(
            host.dispatch_bridge_message(&snap_payload, &up),
            Some(PortalBridgeFromWeb::PluginChromeSnapshot {
                nav_items: vec![],
                titlebar_tools: vec![],
                status_items: vec![],
            })
        );
    }

    #[test]
    fn workspace_bridge_hooks_execute_in_node_vm() {
        let Some(node) = [
            "node",
            "/usr/bin/node",
            "/opt/homebrew/bin/node",
            "/usr/local/bin/node",
        ]
        .into_iter()
        .find(|c| {
            Command::new(c)
                .arg("--version")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        }) else {
            return;
        };
        let cfg = PortalEmbedConfig::new(PathBuf::from("unused"));
        let script = build_at_document_start_script(&cfg).unwrap();
        let tmp = std::env::temp_dir().join(format!(
            "wings-ws-bridge-{}-{}.js",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&tmp, script.as_bytes()).unwrap();
        let open_js =
            encode_host_message_script(&PortalBridgeToWeb::OpenWorkspace(WorkspaceOpenSpec {
                workspace_id: "hermes-bots:screen:ops".into(),
                surface: Some("tool-panel".into()),
                ..Default::default()
            }))
            .unwrap();
        let reveal_js = encode_host_message_script(&PortalBridgeToWeb::RevealPane {
            pane_id: "plugin-workspace:hermes-bots:screen:ops".into(),
        })
        .unwrap();
        let harness = r###"
const a = require("node:assert/strict"), fs = require("node:fs"), vm = require("node:vm");
const src = fs.readFileSync(process.argv[1], "utf8");
const posted = [];
const ctx = {
  console, Date, Math, JSON, Object, Array, String, Number, Boolean, Error, TypeError,
  Promise, Set, Map, isFinite, setTimeout, clearTimeout,
  document: {
    readyState: "complete", title: "", documentElement: { style: {}, appendChild() {} },
    head: { appendChild() {} }, body: { focus() {} }, getElementById: () => null,
    createElement: () => ({ id: "", textContent: "" }), addEventListener() {}
  },
  location: { hash: "", href: "http://127.0.0.1:43210/index.html" },
  history: { state: null, pushState() {}, replaceState() {} },
  addEventListener() {}, removeEventListener() {}
};
ctx.window = ctx;
ctx.webkit = { messageHandlers: { wingsBridge: { postMessage(raw) {
  const m = JSON.parse(raw); posted.push(m);
  if (m.type === "guest.bridge") {
    ctx.__wingsRecv({ type: "host.bridgeResponse", payload: { id: m.id, ok: true, payload: { ok: true, method: m.payload.method, args: m.payload.args } } });
  }
} } } };
vm.runInNewContext(src, ctx);
(async () => {
  for (const k of ["__wingsOpenWorkspace", "__wingsRevealPane", "__wingsOnOpenWorkspace", "__wingsOnRevealPane"]) {
    const d = Object.getOwnPropertyDescriptor(ctx, k);
    a.equal(d.enumerable, false); a.equal(d.writable, false);
  }
  a.equal("openWorkspace" in ctx.hermesDesktop, false);
  a.equal("revealPane" in ctx.hermesDesktop, false);
  a.equal((await ctx.__wingsOpenWorkspace("")).error, "invalid_workspace_id");
  a.equal((await ctx.__wingsRevealPane("")).error, "invalid_pane_id");
  const r1 = await ctx.__wingsOpenWorkspace("hermes-bots:screen:ops", { title: "Ops", surface: "tool-panel", render: () => {}, start: true });
  a.equal(r1.ok, true); a.equal(r1.method, "host.openWorkspace");
  a.deepEqual(JSON.parse(JSON.stringify(r1.args)), ["hermes-bots:screen:ops", { title: "Ops", surface: "tool-panel", start: true }]);
  const protoOpts = Object.create({ route: "/profiles?profile=evil", start: true, title: "Evil" });
  protoOpts.title = "Own";
  const rProto = await ctx.__wingsOpenWorkspace("hermes-bots:screen:ops", protoOpts);
  a.deepEqual(JSON.parse(JSON.stringify(rProto.args)), ["hermes-bots:screen:ops", { title: "Own" }]);
  const r2 = await ctx.__wingsRevealPane("plugin-workspace:hermes-bots:screen:ops");
  a.equal(r2.ok, true); a.equal(r2.method, "host.revealPane");
  const seenO = [], seenR = [];
  const offO = ctx.__wingsOnOpenWorkspace((e) => seenO.push(e.workspaceId));
  const offR = ctx.__wingsOnRevealPane((e) => seenR.push(e.paneId));
  vm.runInNewContext(process.argv[2], ctx);
  vm.runInNewContext(process.argv[3], ctx);
  offO(); offR();
  vm.runInNewContext(process.argv[2], ctx);
  vm.runInNewContext(process.argv[3], ctx);
  a.deepEqual(seenO, ["hermes-bots:screen:ops"]);
  a.deepEqual(seenR, ["plugin-workspace:hermes-bots:screen:ops"]);
  const cd = Object.getOwnPropertyDescriptor(ctx, "__wingsReportPluginChrome");
  a.equal(cd.enumerable, false); a.equal(cd.writable, false);
  a.equal("reportPluginChrome" in ctx.hermesDesktop, false);
  a.equal(ctx.__wingsReportPluginChrome(null), false);
  a.equal(ctx.__wingsReportPluginChrome([]), false);
  const protoSnap = Object.create({ navItems: [{ id: "x", pluginId: "p", label: "X", route: "/x" }] });
  a.equal(ctx.__wingsReportPluginChrome(protoSnap), true);
  a.deepEqual(JSON.parse(JSON.stringify(posted[posted.length - 1].payload)), { navItems: [], titlebarTools: [], statusItems: [] });
  const bigNav = [];
  for (let i = 0; i < 40; i += 1) {
    bigNav.push({ id: "n" + i, pluginId: "kanban", label: "Item " + i, route: "/plugins/kanban/" + i, order: i });
  }
  bigNav.unshift(
    { id: "n0", pluginId: "kanban", label: "Keep\x07Me\n", route: "/plugins/kanban?a=1", icon: "blocks", badge: "9", order: 2.9, extra: { bad: 1 } },
    { id: "bad1", pluginId: "kanban", label: "JS", route: "javascript:alert(1)" },
    { id: "bad2", pluginId: "kanban", label: "Proto", route: "//evil.com/x" },
    { id: "bad3", pluginId: "kanban", label: "Trav", route: "/../secret" },
    { id: "bad4", pluginId: "kanban", label: 123, route: "/ok" },
    { id: "bad:id", pluginId: "kanban", label: "Colon", route: "/ok" },
    { id: "bad5", pluginId: "a".repeat(129), label: "Long", route: "/ok" }
  );
  const okSnap = ctx.__wingsReportPluginChrome({
    navItems: bigNav,
    titlebarTools: [{ id: "t1", pluginId: "radio", label: "L".repeat(150), tooltip: "T".repeat(220), icon: "headphone", order: -1, active: true, fn: () => {} }],
    statusItems: [{ id: "s1", pluginId: "radio", text: "Playing\x1b", side: "LEFT", tooltip: "Now", icon: "headphone", order: 10, clickable: true }]
  });
  a.equal(okSnap, true);
  const sp = JSON.parse(JSON.stringify(posted[posted.length - 1]));
  a.equal(sp.kind, "evt"); a.equal(sp.type, "guest.pluginChromeSnapshot");
  a.equal(sp.payload.navItems.length, 32);
  a.deepEqual(sp.payload.navItems[0], { id: "n0", pluginId: "kanban", label: "KeepMe", route: "/plugins/kanban?a=1", icon: "blocks", badge: "9", order: 2 });
  a.equal(sp.payload.navItems.filter((x) => x.id === "n0").length, 1);
  a.equal(sp.payload.titlebarTools[0].label.length, 128);
  a.equal(sp.payload.titlebarTools[0].tooltip.length, 200);
  a.equal(sp.payload.titlebarTools[0].active, true);
  a.equal("fn" in sp.payload.titlebarTools[0], false);
  a.deepEqual(sp.payload.statusItems, [{ id: "s1", pluginId: "radio", text: "Playing", side: "left", tooltip: "Now", icon: "headphone", order: 10, clickable: true }]);
  process.stdout.write("WS_BRIDGE_OK\n");
})().catch((e) => { console.error(e); process.exit(1); });
"###;
        let out = Command::new(node)
            .args(["-e", harness])
            .arg(&tmp)
            .arg(&open_js)
            .arg(&reveal_js)
            .output()
            .unwrap();
        let _ = std::fs::remove_file(&tmp);
        assert!(
            out.status.success() && String::from_utf8_lossy(&out.stdout).contains("WS_BRIDGE_OK"),
            "stdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[cfg(test)]
#[path = "script_notify_mirror_tests.rs"]
mod notify_mirror_tests;
