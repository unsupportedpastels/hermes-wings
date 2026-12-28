//! Applies gateway-backed display/terminal settings immediately across all open windows when
//! `PUT /api/config` succeeds, using the reply body (or the sent payload if the reply omits
//! the saved config) with zero follow-up gateway reads.

use gpui::{App, BorrowAppContext, Context};
use serde_json::Value;
use wings_protocol::core::config_patch::extract_config_object;
use wings_webview::{DeferredBridgeOp, PortalBridgeToWeb};

use crate::globals::ProtocolClientGlobal;
use crate::reading_anchor;
use crate::text_prefs;
use crate::workspace::WingsWorkspace;

/// Config payload captured from an in-flight `PUT /api/config` for the active profile/connection.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PendingConfigSave {
    sent: Option<Value>,
}

/// Captures a `PUT /api/config` targeted at the active profile and connection.
pub(crate) fn in_save(
    ws: &WingsWorkspace,
    op: &DeferredBridgeOp,
    cx: &App,
) -> Option<PendingConfigSave> {
    let DeferredBridgeOp::Api { request, .. } = op else {
        return None;
    };
    let text = |key: &str| request[key].as_str().map_or("", str::trim);
    let path = text("path").split('?').next();
    if path != Some("/api/config") || !text("method").eq_ignore_ascii_case("PUT") {
        return None;
    }
    let client = &cx.try_global::<ProtocolClientGlobal>()?.0;
    let connection = ws.workspace.overview.active_connection_id.as_deref();
    let elsewhere = |named: &str, here: &str| !named.is_empty() && named != here;
    if elsewhere(text("profile"), client.profile())
        || elsewhere(text("connectionId"), connection.unwrap_or_default())
    {
        return None;
    }
    let sent = request.get("body").and_then(extract_config_object).cloned();
    Some(PendingConfigSave { sent })
}

/// Applies the accepted config save to the shared [`ProtocolClientGlobal`] and re-projects every
/// open workspace window once, preserving each window's reading anchor.
pub(crate) fn saved(pending: Option<PendingConfigSave>, reply: &PortalBridgeToWeb, cx: &mut App) {
    let Some(pending) = pending else {
        return;
    };
    let PortalBridgeToWeb::ApiResponse { ok: true, body, .. } = reply else {
        return;
    };
    if body.as_ref().is_some_and(|b| b["ok"] == false) {
        return;
    }
    let Some(cfg) = body
        .as_ref()
        .and_then(extract_config_object)
        .or(pending.sent.as_ref())
    else {
        return;
    };
    if !cx.has_global::<ProtocolClientGlobal>() {
        return;
    }
    let (changed, next_font) = cx.update_global::<ProtocolClientGlobal, _>(|client, _| {
        let changed = client.0.apply_config_save(cfg);
        (changed, client.0.chat_font_family.clone())
    });
    if let Some(font) = next_font {
        text_prefs::apply_font(font, cx);
    }
    if changed {
        refresh_all_windows(cx);
    }
}

fn refresh_all_windows(cx: &mut App) {
    cx.defer(|cx| {
        let windows: Vec<_> = cx
            .windows()
            .into_iter()
            .filter_map(|window| window.downcast::<WingsWorkspace>())
            .map(|window| {
                let place = window.read_with(cx, |ws, _| reading_anchor::capture(ws));
                (window, place.ok().flatten())
            })
            .collect();
        for (window, place) in windows {
            let _ = window.update(cx, |ws, window, cx: &mut Context<WingsWorkspace>| {
                ws.project_client_now(cx);
                cx.notify();
                window.refresh();
                if let Some(place) = place {
                    reading_anchor::restore(place, window, cx);
                }
            });
        }
    });
}
