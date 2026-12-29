//! Extended UI-thread bridge dispatch.
//!
//! Invoked as a single-line fallthrough from `live_bridge::process_bridge_message`
//! right after `plugin_chrome_bridge::try_handle_bridge`:
//! - Handles workspace-owned `guest.bridge` calls that require GPUI `Window`/`App`
//!   access (`openSessionInTerminal`, `openPreviewInBrowser`, `setKeepAwake`).
//! - Dispatches [`crate::bridge_ops_ext::EXT_ASYNC_METHODS`] off-thread via
//!   `run_off_thread` before `WebViewHost` can emit a synchronous fallback reply
//!   (matching `host_bridge::is_async_bridge_method`).

use gpui::{BorrowAppContext, Context, Window};
use serde_json::{Value, json};
use wings_i18n::{generated::strings, host_bridge as copy};
use wings_platform::external_terminal::{
    OpenInTerminalRequest, open_session_in_terminal, validate_session_id,
};
use wings_platform::keep_awake::Mode as KeepAwakeMode;
use wings_shell::model::ToastTone;
use wings_webview::bridge::{PORTAL_BRIDGE_HANDLER, PortalBridgeFromWeb};
use wings_webview::embed::script_keys::RECORDER_METHOD;
use wings_webview::embed::{
    UpstreamError, script::PORTAL_EMBED_BRIDGE_HANDLER, validate_external_url,
};
use wings_webview::preview_host::PreviewWebViewHost;
use wings_webview::{EditCommand, HostLifecycleState};

use crate::bridge_ops_ext;
use crate::globals::{KeepAwakeGlobal, WebViewHostGlobal};
use crate::live_bridge::run_off_thread;
use crate::live_bridge_helpers::{
    MAX_BRIDGE_PAYLOAD_BYTES, deliver_host_op_reply, first_str, owned_host_op_target,
};
use crate::native_glue;
use crate::runtime::sanitize_error_message;
use crate::upstream::bridge_ops::themes::has_ctrl;
use crate::upstream::open_external_url;
use crate::workspace::WingsWorkspace;
use crate::workspace_actions::session_actions::project_crud::open_terminal_glue;

const UI_METHODS: &[&str] = &[
    "openSessionInTerminal",
    "openPreviewInBrowser",
    "setKeepAwake",
    "contextMenuEdit",
    RECORDER_METHOD,
    "relaunchApp",
    "setDisableF12",
    "minimizeToTray.get",
    "minimizeToTray.set",
    "profiles.snapshot",
    "quickEntry.getSettings",
    "quickEntry.setSettings",
    "openWindow",
    "openSessionWindow",
    "profile.set",
    "profile.remember",
    "revalidateConnection",
    "setup.closed",
    "freeTierChallenge.run",
];

fn is_trusted_handler(handler: &str) -> bool {
    handler == PORTAL_BRIDGE_HANDLER || handler == PORTAL_EMBED_BRIDGE_HANDLER
}

fn is_handled_method(method: &str) -> bool {
    UI_METHODS.contains(&method) || bridge_ops_ext::is_ext_async_method(method)
}

fn may_contain_handled(payload: &str) -> bool {
    payload.contains("guest.bridge")
        && UI_METHODS
            .iter()
            .chain(bridge_ops_ext::EXT_ASYNC_METHODS)
            .any(|name| payload.contains(name))
}

fn is_http_or_https(raw: &str) -> bool {
    raw.get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
        || raw
            .get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
}

fn extract_json_str_field<'a>(slice: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{key}\"");
    let mut offset = 0;
    while let Some(rel) = slice[offset..].find(&needle) {
        let pos = offset + rel;
        let escaped = pos > 0 && slice.as_bytes()[pos - 1] == b'\\';
        if !escaped {
            let after = slice[pos + needle.len()..].trim_start();
            if let Some(val) = after.strip_prefix(':').map(str::trim_start)
                && let Some(inner) = val.strip_prefix('"')
            {
                let end = inner.find('"')?;
                let candidate = &inner[..end];
                if !candidate.contains('\\') {
                    return Some(candidate);
                }
            }
        }
        offset = pos + needle.len();
    }
    None
}

fn oversized_ext_request_id(payload: &str) -> Option<&str> {
    let mut head_end = payload.len().min(1024);
    while !payload.is_char_boundary(head_end) {
        head_end -= 1;
    }
    let mut tail_start = payload.len().saturating_sub(1024);
    while !payload.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    let (head, tail) = (&payload[..head_end], &payload[tail_start..]);
    let field = |k| extract_json_str_field(head, k).or_else(|| extract_json_str_field(tail, k));
    if field("type") != Some("guest.bridge") {
        return None;
    }
    if !field("method").is_some_and(is_handled_method) {
        return None;
    }
    let id = field("id")?;
    (!id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':')))
    .then_some(id)
}

/// Intercepts extended `guest.bridge` calls from the owned primary Portal slot.
///
/// Returns `None` for unrelated messages or untrusted handlers. Returns
/// `Some(None)` when the message targets an extended method but no live owned
/// slot matches the sender (or when an oversized extended payload is rejected
/// immediately). Returns `Some(Some(msg))` once dispatched.
pub(crate) fn try_handle(
    ws: &mut WingsWorkspace,
    handler: &str,
    payload: &str,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) -> Option<Option<PortalBridgeFromWeb>> {
    if !is_trusted_handler(handler) {
        return None;
    }
    if payload.len() > MAX_BRIDGE_PAYLOAD_BYTES {
        let req_id = oversized_ext_request_id(payload)?;
        let Some(target) = owned_host_op_target(&ws.secondary, cx) else {
            return Some(None);
        };
        let reply = json!({ "ok": false, "error": "File exceeds maximum bridge payload size" });
        deliver_host_op_reply(&ws.secondary, Some(target), req_id, reply, cx);
        return Some(None);
    }
    if !may_contain_handled(payload) {
        return None;
    }
    let msg: PortalBridgeFromWeb = serde_json::from_str(payload).ok()?;
    let PortalBridgeFromWeb::BridgeCall { id, method, args } = &msg else {
        return None;
    };
    if !is_handled_method(method) {
        return None;
    }
    let Some(target) = owned_host_op_target(&ws.secondary, cx) else {
        return Some(None);
    };
    if bridge_ops_ext::is_ext_async_method(method) {
        let up = ws.secondary.upstream_arc();
        let (req_id, method_s, args_v) = (id.clone(), method.clone(), args.clone());
        cx.spawn_in(window, async move |weak, cx| {
            let reply = run_off_thread("wings-bridge-ext", move || {
                bridge_ops_ext::try_handle(&up, &method_s, &args_v).unwrap_or_else(
                    || json!({ "ok": false, "error": "unsupported_in_native_embed" }),
                )
            })
            .await
            .unwrap_or_else(|| json!({ "ok": false, "error": "Bridge worker failed." }));
            let _ = weak.update_in(cx, |this, _, cx| {
                deliver_host_op_reply(&this.secondary, Some(target), &req_id, reply, cx);
            });
        })
        .detach();
        return Some(Some(msg));
    }
    match method.as_str() {
        "openSessionInTerminal" => {
            handle_open_session_in_terminal(ws, id, args, target, window, cx);
        }
        "openPreviewInBrowser" => {
            let id = id.clone();
            let reply = move |ws: &WingsWorkspace, value, cx: &mut Context<WingsWorkspace>| {
                deliver_host_op_reply(&ws.secondary, Some(target), &id, value, cx);
            };
            match preview_target(args, cx) {
                Err(error) => reply(ws, error, cx),
                Ok(url) => crate::open_failed::launch_in(
                    ws,
                    cx,
                    move || open_external_url(&url),
                    move |ws, result, cx| {
                        let result = result.unwrap_or_else(|| {
                            Err(UpstreamError::Transport("Browser unavailable".into()))
                        });
                        let value = preview_reply(ws, result, cx);
                        reply(ws, value, cx);
                    },
                ),
            }
        }
        "setKeepAwake" => {
            let reply = handle_set_keep_awake(args, cx);
            deliver_host_op_reply(&ws.secondary, Some(target), id, reply, cx);
        }
        "contextMenuEdit" => {
            let reply = handle_context_menu_edit(ws, args, cx);
            deliver_host_op_reply(&ws.secondary, Some(target), id, reply, cx);
        }
        RECORDER_METHOD => {
            let on = args.first().and_then(Value::as_bool).unwrap_or(false);
            crate::keymap_glue::set_recording(cx.entity_id(), on, cx);
            deliver_host_op_reply(&ws.secondary, Some(target), id, json!({ "ok": true }), cx);
        }
        "openWindow"
        | "openSessionWindow"
        | "profile.set"
        | "profile.remember"
        | "revalidateConnection" => {
            let reply = crate::page_calls::handle(ws, method, args, window, cx);
            deliver_host_op_reply(&ws.secondary, Some(target), id, reply, cx);
        }
        "setup.closed" => {
            deliver_host_op_reply(&ws.secondary, Some(target), id, json!({ "ok": true }), cx);
            let later = args.first().is_some_and(|a| a["later"] == true);
            crate::provider_setup::closed(ws, later, window, cx);
        }
        "freeTierChallenge.run" => {
            crate::free_tier_check::from_page(ws, args, (target, id), window, cx);
        }
        "profiles.snapshot" => {
            let reply = ws.roster_snapshot(cx);
            deliver_host_op_reply(&ws.secondary, Some(target), id, reply, cx);
        }
        _ => {
            let reply = native_glue::handle(method, args, cx)?;
            deliver_host_op_reply(&ws.secondary, Some(target), id, reply, cx);
        }
    }
    Some(Some(msg))
}

fn handle_open_session_in_terminal(
    ws: &WingsWorkspace,
    id: &str,
    args: &[Value],
    target: crate::live_bridge_helpers::HostOpReplyTarget,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let raw_sid = args.first().and_then(Value::as_str).unwrap_or("");
    let session_id = match validate_session_id(raw_sid) {
        Ok(sid) => sid,
        Err(err) => {
            let reply = json!({ "ok": false, "error": err.to_string() });
            deliver_host_op_reply(&ws.secondary, Some(target), id, reply, cx);
            return;
        }
    };
    if !open_terminal_glue::is_local_connection(ws) {
        let reply = json!({
            "ok": false,
            "error": "Opening in terminal is only available for local connections."
        });
        deliver_host_op_reply(&ws.secondary, Some(target), id, reply, cx);
        return;
    }
    let opts = args.get(1);
    let req = OpenInTerminalRequest {
        session_id,
        profile: opts
            .and_then(|v| first_str(v, &["profile"]))
            .map(str::to_owned),
        cwd: opts.and_then(|v| first_str(v, &["cwd"])).map(str::to_owned),
    };
    let req_id = id.to_owned();
    cx.spawn_in(window, async move |weak, cx| {
        let reply = run_off_thread(
            "wings-open-terminal",
            move || match open_session_in_terminal(&req) {
                Ok(()) => json!({ "ok": true }),
                Err(err) => {
                    json!({ "ok": false, "error": sanitize_error_message(&err.to_string(), &[]) })
                }
            },
        )
        .await
        .unwrap_or_else(|| json!({ "ok": false, "error": "Bridge worker failed." }));
        let _ = weak.update_in(cx, |this, _, cx| {
            deliver_host_op_reply(&this.secondary, Some(target), &req_id, reply, cx);
        });
    })
    .detach();
}

fn validate_preview_browser_url(
    raw: &str,
    embed_origin: Option<String>,
) -> Result<String, &'static str> {
    let mut validator = PreviewWebViewHost::new();
    validator.set_embed_origin(embed_origin);
    validator
        .validate_url(raw)
        .map_err(|_| "Only valid http(s) URLs can be opened in the browser.")
}

#[cfg(test)]
fn open_preview_in_browser_with<E>(
    ws: &mut WingsWorkspace,
    args: &[Value],
    mut opener: E,
    cx: &mut Context<WingsWorkspace>,
) -> Value
where
    E: FnMut(&str) -> Result<(), UpstreamError>,
{
    match preview_target(args, cx) {
        Ok(url) => preview_reply(ws, opener(&url), cx),
        Err(error) => error,
    }
}

fn preview_target(args: &[Value], cx: &Context<WingsWorkspace>) -> Result<String, Value> {
    let raw_input = args.first().and_then(Value::as_str).unwrap_or("");
    let raw = raw_input.trim();
    if has_ctrl(raw_input) || !is_http_or_https(raw) {
        return Err(
            json!({ "ok": false, "error": "Only valid http(s) URLs can be opened in the browser." }),
        );
    }
    validate_external_url(raw).map_err(
        |err| json!({"ok":false, "error":sanitize_error_message(&err.to_string(), &[])}),
    )?;
    let origins = cx
        .try_global::<WebViewHostGlobal>()
        .map(WebViewHostGlobal::embed_origins)
        .unwrap_or_default();
    let validate = |origin| {
        validate_preview_browser_url(raw, origin).map_err(|msg| json!({"ok":false,"error":msg}))
    };
    let normalized = validate(origins.first().cloned())?;
    for origin in origins.into_iter().skip(1) {
        validate(Some(origin))?;
    }
    Ok(normalized)
}

fn preview_reply(
    ws: &mut WingsWorkspace,
    result: Result<(), UpstreamError>,
    cx: &mut Context<WingsWorkspace>,
) -> Value {
    match result {
        Ok(()) => json!({ "ok": true }),
        Err(err) => {
            let msg = sanitize_error_message(&err.to_string(), &[]);
            ws.push_toast(
                strings::ARTIFACT_PREVIEW_OPEN_IN_BROWSER_FAILED,
                ws.sanitize_toast_err(&msg, cx),
                ToastTone::Warning,
            );
            cx.notify();
            json!({ "ok": false, "error": msg })
        }
    }
}

fn handle_set_keep_awake(args: &[Value], cx: &mut Context<WingsWorkspace>) -> Value {
    let Some(mode) = args.first().and_then(KeepAwakeMode::parse) else {
        return json!({ "ok": false, "error": "Invalid keep-awake mode." });
    };
    if cx.has_global::<KeepAwakeGlobal>() {
        cx.update_global::<KeepAwakeGlobal, _>(|g, _| g.0.set_mode(mode));
    }
    json!({ "ok": true, "mode": mode.id() })
}

/// Runs an editing verb on the field focused in the visible page. The caller
/// already proved the request came from this window's own mounted page.
fn handle_context_menu_edit(
    ws: &WingsWorkspace,
    args: &[Value],
    cx: &mut Context<WingsWorkspace>,
) -> Value {
    let refused = json!({ "bridgeError": copy::EDIT_UNAVAILABLE });
    let Some(command) = args
        .first()
        .and_then(Value::as_str)
        .and_then(EditCommand::parse)
    else {
        return refused;
    };
    let ran = ws
        .secondary
        .with_host_mut(cx, |host| {
            let shown = !matches!(host.state(), HostLifecycleState::Hidden);
            let page = host.backend_mut().filter(|_| shown);
            page.is_some_and(|b| b.edit_command(command).is_ok())
        })
        .unwrap_or(false);
    if ran { json!({ "ok": true }) } else { refused }
}

/// Forwards an `Edit -> Undo` menu dispatch to the mounted secondary webview when visible.
pub(crate) fn try_secondary_undo(ws: &WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    let sh = &ws.shell;
    let overlay = sh.command_palette_open
        || sh.status_bar_menu.is_some()
        || sh.context_usage_panel.is_some()
        || sh.notifications_open
        || sh.tab_menu_open
        || sh.empty_menu.is_some();
    let visible = !sh.active_nav.is_native()
        && !overlay
        && ws.secondary.slot_handle.is_some()
        && ws.secondary.owns_slot(cx);
    if !visible {
        return;
    }
    let _ = ws.secondary.with_host_mut(cx, |host| {
        let shown = !matches!(host.state(), HostLifecycleState::Hidden);
        if shown && let Some(backend) = host.backend_mut() {
            let _ = backend.edit_command(EditCommand::Undo);
        }
    });
}

#[cfg(test)]
#[path = "live_bridge_ext_tests.rs"]
mod tests;
