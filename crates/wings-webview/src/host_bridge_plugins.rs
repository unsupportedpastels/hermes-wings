//! Desktop plugin `guest.bridge` helpers for [`super`].

use std::path::PathBuf;

use serde_json::{Value, json};

use crate::embed::{PortalUpstream, WsTicketError};

/// Returns `true` for P1-A and P1-B desktop plugin bridge methods that may
/// perform blocking filesystem or network I/O and must run off the GPUI UI
/// thread. `pluginFiles.request` and `signalDeepLinkReady` stay out because
/// they run immediately on the GPUI UI thread.
pub(super) fn is_plugin_async_method(method: &str) -> bool {
    matches!(
        method,
        "desktopPluginsRoot"
            | "readDir"
            | "readFileText"
            | "readPluginSourceTicket"
            | "reconcileDesktopPlugins"
            | "reconcileDesktopPluginsReport"
            | "adoptDesktopHalf"
            | "removeDesktopPlugin"
            | "watchDirectory"
            | "watchPreviewFile"
            | "stopPreviewFileWatch"
            | "pluginDecisions.read"
            | "pluginDecisions.write"
            | "probePluginRepo"
            | "installDesktopPlugin"
            | "pluginFiles.grants"
            | "pluginFiles.revoke"
            | "pluginFiles.op"
    )
}

/// Returns `true` for Settings bridge methods that may wait on the network, a
/// browser, a process or the keychain.
pub fn is_settings_async_method(method: &str) -> bool {
    method.starts_with("cloud.")
        || matches!(
            method,
            "connections.setLaunchMode"
                | "dataUrlReadMax.get"
                | "dataUrlReadMax.set"
                | "fetchLinkTitle"
                | "library.leave"
                | "library.poll"
                | "library.snapshot"
                | "library.start"
                | "presence.get"
                | "requestMicrophoneAccess"
                | "recycleBackend"
                | "uninstall.openAppsSettings"
                | "uninstall.run"
                | "uninstall.summary"
                | "updates.apply"
                | "updates.check"
        )
}

/// Post-processes a deferred `guest.bridge` reply returned by `upstream`.
///
/// For `readPluginSourceTicket`, when `upstream` returns
/// `{ ok: true, path, byteSize }` without already embedding a `ticket`, mints a
/// single-use token from [`PortalUpstream::plugin_source_tickets`].
pub(crate) fn finish_bridge_call(method: &str, val: Value, upstream: &dyn PortalUpstream) -> Value {
    if method != "readPluginSourceTicket"
        || val.get("ok").and_then(Value::as_bool) != Some(true)
        || val.get("ticket").is_some()
    {
        return val;
    }
    let Some(path) = val.get("path").and_then(Value::as_str) else {
        return val;
    };
    let Some(byte_size) = val.get("byteSize").and_then(Value::as_u64) else {
        return val;
    };
    let Some(store) = upstream.plugin_source_tickets() else {
        return json!({
            "ok": false,
            "error": "unsupported",
            "message": "Plugin source reading is unavailable",
            "path": path,
        });
    };
    match store.mint(PathBuf::from(path), byte_size) {
        Ok(ticket) => {
            let mut out = json!({
                "ok": true,
                "ticket": ticket,
                "path": path,
                "byteSize": byte_size,
            });
            if let Some(scope) = upstream.window_scope_token()
                && let Some(obj) = out.as_object_mut()
            {
                obj.insert("scope".to_owned(), Value::String(scope));
            }
            out
        }
        Err(err) => {
            let (code, message) = match err {
                WsTicketError::CapacityExceeded => (
                    "capacity_exceeded",
                    "Too many pending plugin source requests",
                ),
                _ => ("unsupported", "Failed to mint plugin source ticket"),
            };
            json!({
                "ok": false,
                "error": code,
                "message": message,
                "path": path,
            })
        }
    }
}

/// Built-in read-only fallback reply when `upstream.bridge_call` returns `None`.
pub(super) fn fallback_plugin_call(method: &str) -> Option<Value> {
    match method {
        "desktopPluginsRoot" => Some(json!("")),
        "pluginDecisions.read" => Some(json!({ "exists": false, "values": {} })),
        "pluginDecisions.write" => Some(json!({ "ok": true })),
        _ => None,
    }
}
